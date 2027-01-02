//! One child and one turn at a time. Stale events cannot enter a reopened chat.
use super::*;
use w2g_desktop::opencode::AgentEvent;

const MAX_PROMPT: usize = 16 * 1024;
const MAX_HISTORY: usize = 512 * 1024;
const MAX_TURNS: usize = 64;

impl AgentPanel {
    pub(super) const fn busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Starting | Phase::ConfirmModel | Phase::Replying | Phase::Stopping
        )
    }

    pub(super) fn reset_chat(&mut self, cx: &mut Context<Self>) {
        self.end_session(Phase::Idle);
        self.history.clear();
        self.history_bytes = 0;
        self.scroller.update(cx, |s, cx| s.reset(0, cx));
        cx.notify();
    }

    pub(super) fn end_session(&mut self, phase: Phase) {
        self.epoch = self.epoch.wrapping_add(1);
        self.phase = phase;
        self.model = None;
        self.permission = None;
        self.session = None; // Drop terminates this app-owned child.
    }

    pub(super) const fn history_full(&self) -> bool {
        self.history.len() >= MAX_TURNS * 2 || self.history_bytes >= MAX_HISTORY
    }

    pub(super) fn can_send(&self, cx: &App) -> bool {
        self.active
            && self.workspace.is_some()
            && !self.loading
            && !self.saving
            && !self.dirty(cx)
            && self.note_error.is_none()
            && !self.busy()
            && !self.editing
            && !self.prompt.read(cx).value().trim().is_empty()
            && !self.history_full()
    }

    pub(super) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let input = self.prompt.read(cx).value();
        let text = input.trim().to_owned();
        if text.len() > MAX_PROMPT || self.history_bytes.saturating_add(text.len()) > MAX_HISTORY {
            self.end_session(Phase::Failed(AgentError::Limit));
            cx.notify();
            return;
        }
        let fresh = self.session.is_none();
        if fresh && !self.history.is_empty() {
            self.reset_chat(cx);
        }
        if fresh {
            let runtime = self.runtime.clone();
            self.phase = Phase::Starting;
            self.epoch = self.epoch.wrapping_add(1);
            let epoch = self.epoch;
            // Never spawn from paint or block the Studio input loop.
            let launch = cx.background_spawn(async move {
                runtime.open_agent_workspace().map(|workspace| {
                    let child = AgentSession::spawn(workspace.directory());
                    (workspace, child)
                })
            });
            cx.spawn_in(window, async move |panel, cx| {
                let result = launch.await;
                let events = panel
                    .update_in(cx, |p, w, cx| {
                        if p.epoch != epoch {
                            return None;
                        }
                        let (workspace, result) = match result {
                            Ok(opened) => opened,
                            Err(error) => {
                                p.note_error = Some(error);
                                p.end_session(Phase::Idle);
                                cx.notify();
                                return None;
                            }
                        };
                        let current = workspace.instructions().to_owned();
                        p.workspace = Some(workspace);
                        if p.notes.read(cx).value().as_ref() != current {
                            p.notes.update(cx, |i, cx| i.set_value(current, w, cx));
                        }
                        match result {
                            Ok((session, events)) => {
                                p.session = Some(session);
                                Some(events)
                            }
                            Err(error) => {
                                p.end_session(Phase::Failed(error));
                                cx.notify();
                                None
                            }
                        }
                    })
                    .ok()
                    .flatten();
                if let Some(events) = events {
                    while let Ok(event) = events.recv().await {
                        if panel
                            .update(cx, |p, cx| {
                                if p.epoch != epoch {
                                    return false;
                                }
                                p.receive(event, cx);
                                p.epoch == epoch
                            })
                            .unwrap_or(false)
                        {
                            continue;
                        }
                        return;
                    }
                    let _ = panel.update(cx, |p, cx| {
                        if p.epoch == epoch {
                            p.end_session(Phase::Failed(AgentError::Unavailable));
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        } else {
            self.send_ready(&text, false, window, cx);
        }
        cx.notify();
    }

    pub(super) fn confirm_model(
        &mut self,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.active || self.epoch != epoch || self.phase != Phase::ConfirmModel {
            return;
        }
        let question = self.prompt.read(cx).value().trim().to_owned();
        self.send_ready(&question, true, window, cx);
        cx.notify();
    }

    fn send_ready(&mut self, text: &str, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(s), Some(workspace)) = (&self.session, &self.workspace) else {
            return;
        };
        if text.is_empty()
            || text.len() > MAX_PROMPT
            || self.history_bytes.saturating_add(text.len()) > MAX_HISTORY
        {
            self.end_session(Phase::Failed(AgentError::Limit));
            return;
        }
        let command = if first {
            workspace.first_prompt(text)
        } else {
            text.to_owned()
        };
        if let Err(e) = s.prompt(command) {
            self.end_session(Phase::Failed(e));
            return;
        }
        self.phase = Phase::Replying;
        self.history_bytes += text.len();
        self.history.extend([
            Line {
                user: true,
                text: text.to_owned(),
            },
            Line {
                user: false,
                text: String::new(),
            },
        ]);
        self.scroller.update(cx, |s, cx| {
            s.append(2, cx);
        });
        self.prompt
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn receive(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        match event {
            AgentEvent::Ready { model }
                if self.phase == Phase::Starting && self.model.is_none() =>
            {
                self.model = Some(model);
                self.phase = Phase::ConfirmModel;
            }
            AgentEvent::Ready { .. } => self.end_session(Phase::Failed(AgentError::Protocol)),
            AgentEvent::Text(text) if self.phase == Phase::Replying => {
                if self.history_bytes.saturating_add(text.len()) > MAX_HISTORY {
                    self.end_session(Phase::Failed(AgentError::Limit));
                } else if let Some(last) = self.history.last_mut().filter(|l| !l.user) {
                    last.text.push_str(&text);
                    self.history_bytes += text.len();
                    let index = self.history.len() - 1;
                    self.scroller.update(cx, |s, cx| {
                        s.remeasure_items(index..index + 1, cx);
                    });
                }
            }
            AgentEvent::Permission { id, description }
                if self.phase == Phase::Replying && self.permission.is_none() =>
            {
                self.permission = Some((id, description));
            }
            AgentEvent::Permission { .. } => {
                self.end_session(Phase::Failed(AgentError::Protocol));
            }
            AgentEvent::TurnComplete if self.phase == Phase::Stopping => {
                self.end_session(Phase::Stopped)
            }
            AgentEvent::TurnComplete => {
                self.permission = None;
                self.phase = Phase::Idle;
            }
            AgentEvent::Cancelled => {
                self.end_session(Phase::Stopped);
            }
            AgentEvent::Failed(e) => {
                self.end_session(Phase::Failed(e));
            }
            AgentEvent::Text(_) => {}
        }
        cx.notify();
    }

    pub(super) fn answer(&mut self, epoch: u64, id: u64, allow: bool, cx: &mut Context<Self>) {
        if !self.active
            || self.epoch != epoch
            || self.phase != Phase::Replying
            || self.permission.as_ref().is_none_or(|p| p.0 != id)
        {
            return;
        }
        self.permission = None;
        if let Some(s) = &self.session
            && let Err(e) = s.permission(id, allow)
        {
            self.end_session(Phase::Failed(e));
        }
        cx.notify();
    }

    pub(super) fn stop(&mut self, cx: &mut Context<Self>) {
        self.permission = None;
        if matches!(self.phase, Phase::Starting | Phase::ConfirmModel) {
            self.end_session(Phase::Stopped);
        } else if self.phase == Phase::Replying
            && let Some(s) = &self.session
        {
            match s.cancel() {
                Ok(()) => self.phase = Phase::Stopping,
                Err(e) => self.end_session(Phase::Failed(e)),
            }
        }
        cx.notify();
    }
}
