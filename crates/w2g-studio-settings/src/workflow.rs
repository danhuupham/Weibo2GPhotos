//! The editor owns a draft, never a writable reference to an imported file.

use crate::search::SectionExt;
use crate::view::{button, note, title, warning};
use crate::{Section, SettingsPane};
use gpui::{
    App, Context, Div, Entity, Focusable, PathPromptOptions, Subscription, Window, div, prelude::*,
};
use gpui_component::{
    button::ButtonVariants,
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    live_region::LiveRegion,
    v_flex,
};
use w2g_platform::workflow::{self, WorkflowError};
use w2g_studio_core::icons;
use w2g_studio_core::input::modal_open;
use w2g_studio_core::locale::{message, tr};

#[derive(Clone, Copy)]
enum Status {
    Unloaded,
    Loading { reload: bool },
    Unavailable(WorkflowError),
    Editing,
    Importing,
    Saved,
    Failed(WorkflowError),
}

fn error_message(error: WorkflowError) -> String {
    match error {
        WorkflowError::InvalidPath => {
            tr("Select a regular Markdown (.md) file using an absolute path, not a link.").into()
        }
        WorkflowError::InvalidText => {
            tr("Use nonempty UTF-8 Markdown without null characters.").into()
        }
        WorkflowError::TooLarge => message(
            "The personal workflow cannot exceed {} KiB.",
            &[&(workflow::MAX_BYTES / 1024)],
        ),
        WorkflowError::Read => tr("Cannot read the personal workflow. Check file access.").into(),
        WorkflowError::Write => {
            tr("Cannot save the personal workflow. Check app home permissions and try again.")
                .into()
        }
        WorkflowError::Conflict => {
            tr("The saved note changed. Copy your edits, then revert to load the latest version.")
                .into()
        }
    }
}

pub(super) struct Draft {
    input: Entity<TextareaState>,
    saved: Option<String>,
    pub(super) dirty: bool,
    status: Status,
    read_generation: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    read_gate: Option<async_channel::Sender<()>>,
}

impl Draft {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let input = cx.new(|cx| TextareaState::new(window, cx));
        subscriptions.push(cx.subscribe(&input, |pane, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                pane.workflow.changed(cx);
                cx.notify();
            }
        }));
        Self {
            input,
            saved: None,
            dirty: false,
            status: Status::Unloaded,
            read_generation: 0,
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            read_gate: None,
        }
    }

    fn changed(&mut self, cx: &App) {
        let text = self.input.read(cx).value();
        self.dirty = text.as_ref() != self.saved.as_deref().unwrap_or_default();
        self.status = match workflow::validate(&text) {
            Err(error) if self.dirty => Status::Failed(error),
            _ => Status::Editing,
        };
    }

    fn reset(&mut self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| {
            input.set_value(self.saved.clone().unwrap_or_default(), window, cx);
        });
        self.dirty = false;
        self.status = Status::Editing;
    }

    fn editable(&self) -> bool {
        !matches!(
            self.status,
            Status::Unloaded | Status::Loading { .. } | Status::Unavailable(_) | Status::Importing
        )
    }
}

impl SettingsPane {
    /// Receive a signal after the next disk read, then drop the receiver to release its result.
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn hold_next_workflow_read_for_test(&mut self) -> async_channel::Receiver<()> {
        let (signal, held) = async_channel::bounded(1);
        self.workflow.read_gate = Some(signal);
        held
    }

    pub(super) fn load_workflow(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.runtime.is_demo()
            || self.saving_settings == Some(Section::Assistant)
            || matches!(self.workflow.status, Status::Importing)
        {
            return;
        }
        if let Status::Loading { reload } = &mut self.workflow.status {
            // Re-entry can race a completed disk read whose result is still queued.
            *reload = true;
            return;
        }
        self.workflow.read_generation = self.workflow.read_generation.wrapping_add(1);
        let generation = self.workflow.read_generation;
        self.workflow.status = Status::Loading { reload: false };
        let path = self.runtime.workflow_path();
        let task = cx.background_spawn(async move { workflow::load(&path) });
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let gate = self.workflow.read_gate.take();
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            if let Some(gate) = gate {
                let _ = gate.try_send(());
                gate.closed().await;
            }
            let _ = view.update_in(cx, |pane, window, cx| {
                let draft = &mut pane.workflow;
                // Discard can cancel a Revert and a later visit can already be loading again.
                if generation != draft.read_generation {
                    return;
                }
                let Status::Loading { reload } = draft.status else {
                    return;
                };
                if reload {
                    draft.status = Status::Unloaded;
                    pane.load_workflow(window, cx);
                    return;
                }
                match result {
                    Ok(saved) => {
                        draft.saved = saved;
                        draft.reset(window, cx);
                    }
                    Err(error) if draft.dirty => draft.status = Status::Failed(error),
                    Err(error) => draft.status = Status::Unavailable(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn discard_workflow(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.workflow.dirty && self.saving_settings != Some(Section::Assistant) {
            self.workflow.reset(window, cx);
        }
    }

    fn workflow_active(&self, window: &mut Window, cx: &mut App) -> bool {
        !self.runtime.is_demo()
            && self.visible_page.get() == Some(Section::Assistant)
            && self.settings.read(cx).selected_index().page_ix == Section::Assistant.index().page_ix
            && !modal_open(window, cx)
    }

    fn import_workflow(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.workflow_active(window, cx)
            || !self.workflow.editable()
            || self.workflow.dirty
            || self.saving_settings.is_some()
        {
            return;
        }
        let previous = std::mem::replace(&mut self.workflow.status, Status::Importing);
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Choose a Markdown (.md) file").into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    cx.background_spawn(async move {
                        workflow::load(&paths[0])?
                            .ok_or(WorkflowError::Read)
                            .map(Some)
                    })
                    .await
                }
                Ok(Ok(_)) => Ok(None),
                _ => Err(WorkflowError::Read),
            };
            let _ = view.update_in(cx, |pane, window, cx| {
                if !matches!(pane.workflow.status, Status::Importing) {
                    return;
                }
                pane.workflow.status = previous;
                if pane.workflow_active(window, cx) {
                    match result {
                        Ok(Some(text)) => {
                            let draft = &mut pane.workflow;
                            draft
                                .input
                                .update(cx, |input, cx| input.set_value(text, window, cx));
                            draft.changed(cx);
                            draft.input.focus_handle(cx).focus(window, cx);
                        }
                        Ok(None) => {}
                        Err(error) => pane.workflow.status = Status::Failed(error),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn can_save_workflow(&self) -> bool {
        self.workflow.dirty
            && self.workflow.editable()
            && self.saving_settings.is_none()
            && !matches!(
                self.workflow.status,
                Status::Failed(WorkflowError::TooLarge | WorkflowError::InvalidText)
            )
    }

    pub(super) fn save_workflow(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.workflow_active(window, cx) || !self.can_save_workflow() {
            return;
        }
        let text = self.workflow.input.read(cx).value();
        let expected = self.workflow.saved.clone();
        let path = self.runtime.workflow_path();
        self.begin_settings_save(Section::Assistant, cx);
        let task = cx.background_spawn(async move {
            workflow::save(&path, expected.as_deref(), &text).map(|()| text)
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |pane, window, cx| {
                pane.finish_settings_save(cx);
                let draft = &mut pane.workflow;
                match result {
                    Ok(text) => {
                        draft.saved = Some(text.to_string());
                        draft.changed(cx);
                        if !draft.dirty {
                            draft.status = Status::Saved;
                        }
                    }
                    Err(error) => draft.status = Status::Failed(error),
                }
                pane.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn workflow_actions(&self, inert: bool, cx: &Context<'_, Self>) -> Div {
        let retry = matches!(self.workflow.status, Status::Unavailable(_));
        h_flex()
            .gap_2()
            .child(
                button(
                    "workflow-save",
                    tr("Save changes"),
                    !inert && self.can_save_workflow(),
                    cx.listener(|pane, _, window, cx| pane.save_workflow(window, cx)),
                )
                .primary()
                .map(w2g_studio_core::theme::save_shortcut)
                .debug_selector(|| "workflow-save".into()),
            )
            .child(
                button(
                    "workflow-revert",
                    if retry {
                        tr("Retry loading")
                    } else {
                        tr("Revert Draft")
                    },
                    !inert
                        && self.saving_settings.is_none()
                        && (retry || (self.workflow.dirty && self.workflow.editable())),
                    cx.listener(|pane, _, window, cx| {
                        if pane.workflow_active(window, cx) {
                            pane.load_workflow(window, cx);
                        }
                    }),
                )
                .when(retry, |button| button.icon(icons::REFRESH))
                .debug_selector(|| "workflow-revert".into()),
            )
    }

    pub(super) fn workflow_editor(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        if self.runtime.is_demo() {
            return note(
                gpui::text!(tr(
                    "Personal workflows are unavailable in the offline demo."
                )),
                cx,
            );
        }
        let draft = &self.workflow;
        let busy = self.saving_settings.is_some() || !draft.editable();
        let inert = modal_open(window, cx);
        let status = match draft.status {
            _ if self.saving_settings == Some(Section::Assistant) => tr("Saving…").to_owned(),
            Status::Unloaded | Status::Loading { .. } | Status::Importing => {
                tr("Loading…").to_owned()
            }
            Status::Unavailable(err) | Status::Failed(err) => error_message(err),
            Status::Saved => tr("Changes saved").to_owned(),
            Status::Editing if draft.dirty => {
                tr("Save or revert your draft before importing another file.").to_owned()
            }
            Status::Editing => message(
                "Type your preferences or import a .md file (up to {} KiB).",
                &[&(workflow::MAX_BYTES / 1024)],
            ),
        };
        let info = if matches!(draft.status, Status::Unavailable(_) | Status::Failed(_)) {
            warning(gpui::text!(status.clone()), cx)
        } else {
            note(gpui::text!(status.clone()), cx)
        };
        let import = button(
            "workflow-import",
            tr("Import Markdown…"),
            !inert && !busy && !draft.dirty,
            cx.listener(|pane, _, window, cx| pane.import_workflow(window, cx)),
        )
        .icon(icons::OPEN_PATH)
        .debug_selector(|| "workflow-import".into());
        let height = (window.viewport_size().height * 0.31)
            .clamp(window.rem_size() * 8., window.rem_size() * 18.);
        let help = tr(
            "workflow show prints the note. mcp --share-workflow sends the entire note to the client at startup. Use only trusted clients. Set the same absolute --home or W2G_HOME and restart MCP after edits.",
        );
        v_flex()
            .gap_2()
            .min_w_0()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_between()
                    .child(title(tr("Personal workflow")))
                    .child(import),
            )
            .child(
                info.child(
                    LiveRegion::new("workflow-status", status)
                        .size_0()
                        .overflow_hidden(),
                ),
            )
            .when(!matches!(draft.status, Status::Unavailable(_)), |panel| {
                panel.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .h(height)
                        .when(!inert, |container| {
                            container.debug_selector(|| "workflow-editor".into()).child(
                                Textarea::new(&draft.input)
                                    .aria_label(tr("Personal workflow"))
                                    .readonly(busy)
                                    .h(height),
                            )
                        }),
                )
            })
            .child(note(gpui::text!(id = "workflow-sharing-help", help), cx))
    }
}
