use super::*;
use gpui::{Role, div, px};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, Textarea},
    message::{Message, MessageAlignment, MessageContent},
    message_scroller::MessageScroller,
    v_flex,
};
use std::time::Duration;
use w2g_studio_core::input::sync_input_placeholder;

impl AgentPanel {
    const fn status(&self) -> &'static str {
        if self.loading {
            return "Opening your agent workspace…";
        }
        if let Some(error) = self.note_error {
            return match error {
                WorkflowError::Conflict => {
                    "Instructions changed outside Studio. Copy your draft before reloading the saved text."
                }
                WorkflowError::TooLarge => "Instructions must fit within 64 KiB.",
                WorkflowError::InvalidText => "Use valid Markdown text without null characters.",
                _ => {
                    "Cannot open or save these instructions. Check access to the app’s agent folder."
                }
            };
        }
        if self.saving {
            return "Saving instructions…";
        }
        if self.permission.is_some() {
            return "OpenCode needs your permission.";
        }
        match self.phase {
            Phase::Idle if self.history_full() => {
                "Chat limit reached. Start a new chat to continue."
            }
            Phase::Idle => "",
            Phase::ConfirmModel => "Send your message and saved instructions to this model?",
            Phase::Starting => "Starting OpenCode…",
            Phase::Replying => "OpenCode is working…",
            Phase::Stopping => "Stopping OpenCode…",
            Phase::Stopped => "Stopped. The next message starts a new session.",
            Phase::Failed(error) => match error {
                AgentError::Missing => {
                    "OpenCode was not found. Install it on PATH, configure a provider in OpenCode, then reopen Studio."
                }
                AgentError::Auth => {
                    "OpenCode needs a configured provider. Sign in from OpenCode, then retry."
                }
                AgentError::Unavailable => {
                    "OpenCode stopped or its provider is unavailable. Check OpenCode in a terminal, then retry."
                }
                AgentError::Protocol => {
                    "Studio supports OpenCode 2.7.0. Check the installed version if the connection or request fails."
                }
                AgentError::Timeout => "OpenCode timed out. No request was retried.",
                AgentError::Busy => "OpenCode is busy. Start a new chat to retry.",
                AgentError::Limit => {
                    "Message or chat limit reached. Shorten your message or start a new chat."
                }
            },
        }
    }

    pub(super) fn footer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let _locale = theme::paint_scope(cx);
        let status = self.status();
        let mut footer = v_flex().w_full().min_w_0().gap_2();
        if !status.is_empty() {
            footer = footer.child(
                div()
                    .id("agent-status")
                    .debug_selector(|| "agent-status".into())
                    .role(Role::Status)
                    .aria_label(tr(status))
                    .text_sm()
                    .child(tr(status)),
            );
        }
        if let Some(model) = &self.model {
            footer = footer.child(
                div()
                    .id("agent-session-model")
                    .role(Role::Label)
                    .aria_label(format!("{}: {model}", tr("OpenCode model")))
                    .text_sm()
                    .child(format!("{}: {model}", tr("OpenCode model"))),
            );
        }
        if self.phase == Phase::ConfirmModel {
            let epoch = self.epoch;
            footer = footer.child(
                Button::new("agent-confirm-model")
                    .primary()
                    .debug_selector(|| "agent-confirm-model".into())
                    .label(tr("Send with this model"))
                    .on_click(cx.listener(move |p, _, w, cx| p.confirm_model(epoch, w, cx))),
            );
        }
        if self.note_error.is_some() {
            footer = footer.child(
                Button::new("reload-agent-instructions")
                    .label(tr("Reload saved instructions"))
                    .disabled(self.loading || self.saving)
                    .on_click(cx.listener(|p, _, w, cx| p.load_workspace(w, cx))),
            );
        }
        if self.editing && self.note_error.is_some() && self.dirty(cx) {
            footer = footer.child(
                Button::new("agent-discard-draft")
                    .label(tr("Discard my draft"))
                    .disabled(self.saving || self.loading)
                    .on_click(cx.listener(|p, _, w, cx| {
                        if let Some(ws) = &p.workspace {
                            let original = ws.instructions().to_owned();
                            p.notes.update(cx, |i, cx| i.set_value(original, w, cx));
                            p.note_error = None;
                            p.load_workspace(w, cx);
                        }
                    })),
            );
        }
        if self.editing {
            return footer;
        }
        if let Some((id, description)) = &self.permission {
            let id = *id;
            let epoch = self.epoch;
            footer = footer.child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().warning)
                    .child(
                        div()
                            .id("agent-permission-details")
                            .role(Role::Label)
                            .aria_label(description.clone())
                            .max_h(content_viewport(window).height * 0.20)
                            .overflow_y_scroll()
                            .text_sm()
                            .child(description.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("agent-deny")
                                    .debug_selector(|| "agent-deny".into())
                                    .label(tr("Deny"))
                                    .on_click(cx.listener(move |p, _, _, cx| {
                                        p.answer(epoch, id, false, cx)
                                    })),
                            )
                            .child(
                                Button::new("agent-allow-once")
                                    .debug_selector(|| "agent-allow-once".into())
                                    .label(tr("Allow once"))
                                    .on_click(cx.listener(move |p, _, _, cx| {
                                        p.answer(epoch, id, true, cx)
                                    })),
                            ),
                    ),
            );
        }
        sync_input_placeholder(&self.prompt, "Ask about your library…", window, cx);
        let input = Input::new(&self.prompt)
            .aria_label(tr("Message to OpenCode"))
            .cleanable(true)
            .disabled(self.busy());
        let send = Button::new("agent-send")
            .primary()
            .label(tr("Send message"))
            .debug_selector(|| "agent-send".into())
            .disabled(!self.can_send(cx))
            .on_click(cx.listener(|p, _, w, cx| p.send(w, cx)));
        footer.child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "agent-prompt".into())
                        .flex_1()
                        .min_w_0()
                        .child(input),
                )
                .when_else(
                    self.busy(),
                    |r| {
                        r.child(
                            Button::new("agent-stop")
                                .debug_selector(|| "agent-stop".into())
                                .label(tr(
                                    if matches!(self.phase, Phase::Starting | Phase::ConfirmModel) {
                                        "Cancel"
                                    } else {
                                        "Stop"
                                    },
                                ))
                                .disabled(self.phase == Phase::Stopping)
                                .on_click(cx.listener(|p, _, _, cx| p.stop(cx))),
                        )
                    },
                    |r| r.child(send),
                ),
        )
    }
}

impl Render for AgentPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _locale = theme::paint_scope(cx);
        let busy = self.busy();
        let mut main = v_flex()
            .id("studio-agent-panel")
            .debug_selector(|| "studio-agent-panel".into())
            .min_w_0()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("agent-edit-instructions")
                            .label(tr(if self.editing {
                                "Back to chat"
                            } else {
                                "Instructions"
                            }))
                            .debug_selector(|| "agent-edit-instructions".into())
                            .disabled(busy)
                            .on_click(cx.listener(|p, _, w, cx| {
                                p.editing = !p.editing;
                                if !p.editing {
                                    p.flush_notes(w, cx);
                                    p.prompt.focus_handle(cx).focus(w, cx);
                                } else {
                                    p.notes.focus_handle(cx).focus(w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .when(!self.editing && !self.history.is_empty(), |r| {
                        r.child(
                            Button::new("agent-new-chat")
                                .ghost()
                                .label(tr("New chat"))
                                .disabled(busy)
                                .on_click(cx.listener(|p, _, _, cx| p.reset_chat(cx))),
                        )
                    }),
            );
        if self.editing {
            return main
                .child(div().text_sm().child(tr(
                    "Instructions are saved on this device and included with your first message in each new chat.",
                )))
                .child(
                    Textarea::new(&self.notes)
                        .aria_label(tr("Agent instructions"))
                        .disabled(self.loading || self.workspace.is_none()),
                );
        }
        main = main.child(div().text_sm().text_color(cx.theme().muted_foreground)
            .child(tr("Your OpenCode provider may receive your messages, saved instructions, library paths and tool results, and applies its own routing, retention and charges. Review tool requests before allowing them.")));
        if self.history.is_empty() {
            main.child(
                div()
                    .text_sm()
                    .child(tr("Try: Suggest a Vietnamese name for an album.")),
            )
        } else {
            let owner = cx.weak_entity();
            main.child(
                MessageScroller::new(
                    "agent-transcript",
                    self.scroller.clone(),
                    move |index, _, cx| {
                        owner
                            .read_with(cx, |p, _| {
                                let Some(line) = p.history.get(index) else {
                                    return gpui::Empty.into_any_element();
                                };
                                let title = if line.user { tr("You") } else { "OpenCode" };
                                Message::new()
                                    .id(("agent-message", index))
                                    .alignment(if line.user {
                                        MessageAlignment::End
                                    } else {
                                        MessageAlignment::Start
                                    })
                                    .content(
                                        MessageContent::new().child(
                                            v_flex()
                                                .min_w_0()
                                                .child(div().text_xs().child(title))
                                                .child(
                                                    div()
                                                        .id(("agent-message-text", index))
                                                        .role(Role::Label)
                                                        .aria_label(line.text.clone())
                                                        .text_sm()
                                                        .child(line.text.clone()),
                                                ),
                                        ),
                                    )
                                    .into_any_element()
                            })
                            .unwrap_or_else(|_| gpui::Empty.into_any_element())
                    },
                )
                .with_jump_button_label(tr("Latest message"))
                .with_jump_button_transition(Duration::ZERO)
                .h((content_viewport(window).height * 0.42).max(px(80.)))
                .w_full(),
            )
        }
    }
}
