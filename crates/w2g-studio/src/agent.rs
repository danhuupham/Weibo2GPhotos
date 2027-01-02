//! The optional OpenCode sheet. No process or model is started until Send.
mod chat;
mod instructions;
mod view;

use gpui::{App, Context, Entity, Focusable as _, Render, Subscription, Task, Window, prelude::*};
use gpui_component::{
    WindowExt,
    input::{InputEvent, InputState, TextareaState},
    message_scroller::MessageScrollerState,
};
use w2g_desktop::{
    opencode::{AgentError, AgentSession},
    runtime::DesktopRuntime,
};
use w2g_platform::workflow::{StudioWorkspace, WorkflowError};
use w2g_studio_core::{input::content_viewport, locale::tr, theme};

use crate::root::StudioRoot;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Starting,
    ConfirmModel,
    Replying,
    Stopping,
    Stopped,
    Failed(AgentError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentClose {
    Ready,
    Saving,
    NeedsEditing,
}

struct Line {
    user: bool,
    text: String,
}

pub(crate) struct AgentPanel {
    runtime: DesktopRuntime,
    active: bool,
    workspace: Option<StudioWorkspace>,
    loading: bool,
    saving: bool,
    editing: bool,
    note_error: Option<WorkflowError>,
    save_timer: Option<Task<()>>,
    notes: Entity<TextareaState>,
    prompt: Entity<InputState>,
    session: Option<AgentSession>,
    epoch: u64,
    phase: Phase,
    model: Option<String>,
    permission: Option<(u64, String)>,
    history: Vec<Line>,
    history_bytes: usize,
    scroller: Entity<MessageScrollerState>,
    _controls: Vec<Subscription>,
}

impl AgentPanel {
    fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let prompt = cx.new(|cx| InputState::new(window, cx));
        let notes = cx.new(|cx| TextareaState::new(window, cx).rows(7));
        let edits = cx.subscribe_in(&notes, window, |panel, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::Change) {
                panel.note_changed(w, cx);
            }
        });
        let send = cx.subscribe_in(&prompt, window, |panel, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                panel.send(w, cx);
            }
            cx.notify();
        });
        Self {
            runtime,
            active: false,
            workspace: None,
            loading: false,
            saving: false,
            editing: false,
            note_error: None,
            save_timer: None,
            notes,
            prompt,
            session: None,
            epoch: 0,
            phase: Phase::Idle,
            model: None,
            permission: None,
            history: Vec::new(),
            history_bytes: 0,
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            _controls: vec![edits, send],
        }
    }

    fn deactivate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active = false;
        self.end_session(Phase::Idle);
        self.history.clear();
        self.history_bytes = 0;
        self.scroller.update(cx, |s, cx| s.reset(0, cx));
        self.save_timer = None;
        self.flush_notes(window, cx);
    }
}

struct Footer {
    panel: Entity<AgentPanel>,
    _redraw: Subscription,
}

impl Render for Footer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.panel.update(cx, |panel, cx| panel.footer(window, cx))
    }
}

impl StudioRoot {
    pub(crate) fn open_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.runtime.is_demo()
            || self.agent_open
            || window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
            || self.discard_dialog.is_some()
        {
            return;
        }
        self.return_focus = self.capture_return_focus(window, cx);
        self.invalidate_workspace_actions(cx);
        self.agent_open = true;
        let panel = self
            .agent
            .get_or_insert_with(|| cx.new(|cx| AgentPanel::new(self.runtime.clone(), window, cx)))
            .clone();
        panel.update(cx, |p, cx| {
            p.active = true;
            if !p.loading && !p.saving && p.note_error.is_none() && !p.dirty(cx) {
                p.load_workspace(window, cx);
            }
        });
        let footer = cx.new(|cx| Footer {
            panel: panel.clone(),
            _redraw: cx.observe(&panel, |_, _, cx| cx.notify()),
        });
        let state = panel.read(cx);
        let focus = if state.editing {
            state.notes.focus_handle(cx)
        } else {
            state.prompt.focus_handle(cx)
        };
        let first = std::cell::Cell::new(true);
        let owner = cx.weak_entity();
        window.open_sheet(cx, move |sheet, window, cx| {
            let _locale = theme::paint_scope(cx);
            if first.replace(false) {
                focus.focus(window, cx);
            }
            let owner = owner.clone();
            sheet
                .title(tr("Agent"))
                .size((window.rem_size() * 33.).min(content_viewport(window).width * 0.94))
                .child(panel.clone())
                .footer(footer.clone())
                .on_close(move |_, window, cx| {
                    let _ = owner.update(cx, |root, cx| root.finish_agent(window, cx));
                })
        });
        self.project_notices(window, cx);
        cx.notify();
    }

    pub(crate) fn finish_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent_open {
            return;
        }
        self.agent_open = false;
        if let Some(panel) = &self.agent {
            panel.update(cx, |p, cx| p.deactivate(window, cx));
        }
        self.invalidate_workspace_actions(cx);
        let previous = self.return_focus.take();
        self.restore_return_focus(previous, window, cx);
        cx.notify();
    }

    /// Do not let native quit or close-to-tray orphan a turn or silently lose a draft.
    pub(crate) fn prepare_agent_close(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        self.prepare_agent_shutdown(w, cx) == AgentClose::Ready
    }

    /// Consume a native runtime quit once, then retain the intent only while
    /// the agent's local write is actually outstanding.
    pub(crate) fn poll_agent_quit(
        &mut self,
        waiting: &mut bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AgentClose> {
        if !self.runtime.quit_requested() && !*waiting {
            return None;
        }
        let decision = self.prepare_agent_shutdown(w, cx);
        *waiting = decision == AgentClose::Saving;
        Some(decision)
    }

    /// An explicit tray/IPC quit can resume after a successful write. A failed
    /// or conflicting draft needs user attention, never a silent discard.
    pub(crate) fn prepare_agent_shutdown(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AgentClose {
        if let Some(panel) = self.agent.clone()
            && panel.read(cx).notes_pending(cx)
        {
            if !self.agent_open {
                self.open_agent(w, cx);
            }
            return panel.update(cx, |p, cx| {
                p.editing = true;
                p.flush_notes(w, cx);
                cx.notify();
                if p.saving {
                    AgentClose::Saving
                } else {
                    AgentClose::NeedsEditing
                }
            });
        }
        if self.agent_open {
            w.close_sheet(cx);
            self.finish_agent(w, cx);
        }
        AgentClose::Ready
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod tests;
