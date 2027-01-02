use super::*;
use std::time::Duration;

impl AgentPanel {
    pub(super) fn dirty(&self, cx: &App) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|w| self.notes.read(cx).value().as_ref() != w.instructions())
    }

    pub(super) fn notes_pending(&self, cx: &App) -> bool {
        self.saving || self.dirty(cx)
    }

    pub(super) fn load_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.saving {
            return;
        }
        self.loading = true;
        let runtime = self.runtime.clone();
        let load = cx.background_spawn(async move { runtime.open_agent_workspace() });
        cx.spawn_in(window, async move |panel, cx| {
            let result = load.await;
            let _ = panel.update_in(cx, |p, window, cx| {
                p.loading = false;
                match result {
                    Ok(w) => {
                        p.note_error = None;
                        let text = w.instructions().to_owned();
                        p.workspace = Some(w);
                        p.notes.update(cx, |i, cx| i.set_value(text, window, cx));
                    }
                    Err(e) => {
                        p.note_error = Some(e);
                    }
                }
                p.runtime.set_agent_notes_pending(p.notes_pending(cx));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn note_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.runtime.set_agent_notes_pending(self.notes_pending(cx));
        if !self.dirty(cx) || self.loading {
            return;
        }
        if !matches!(self.note_error, Some(WorkflowError::Conflict)) {
            self.note_error = None;
        }
        if self.session.is_some() {
            self.reset_chat(cx);
        }
        let timer = cx.background_executor().timer(Duration::from_millis(400));
        self.save_timer = Some(cx.spawn_in(window, async move |panel, cx| {
            timer.await;
            let _ = panel.update_in(cx, |p, w, cx| p.flush_notes(w, cx));
        }));
        cx.notify();
    }

    pub(super) fn flush_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.saving || self.note_error.is_some() || !self.dirty(cx) {
            return;
        }
        let Some(mut workspace) = self.workspace.clone() else {
            return;
        };
        let text = self.notes.read(cx).value().to_string();
        self.saving = true;
        self.runtime.set_agent_notes_pending(true);
        let save = cx.background_spawn(async move { workspace.save(&text).map(|()| workspace) });
        cx.spawn_in(window, async move |panel, cx| {
            let result = save.await;
            let _ = panel.update_in(cx, |p, w, cx| {
                p.saving = false;
                match result {
                    Ok(written) => {
                        p.workspace = Some(written);
                        // Serialize a newer edit behind the write that was already in flight.
                        p.flush_notes(w, cx);
                    }
                    Err(e) => {
                        p.note_error = Some(e);
                    }
                }
                p.runtime.set_agent_notes_pending(p.notes_pending(cx));
                p.runtime.notify_agent_save_finished();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
