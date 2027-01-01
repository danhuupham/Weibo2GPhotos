//! A short receipt on the control that copied a value inside a dialog.
//! Key the state to the displayed result, not to the window or workspace.

use std::time::Duration;

use gpui::{ClipboardItem, Context, Task};

#[derive(Default)]
pub struct CopyFeedback {
    field: Option<&'static str>,
    expiry: Option<Task<()>>,
}

impl CopyFeedback {
    #[must_use]
    pub fn copied(&self, field: &'static str) -> bool {
        self.field == Some(field)
    }

    /// Call only after the dialog owner validates the current action/target.
    pub fn copy(&mut self, field: &'static str, text: String, cx: &mut Context<'_, Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.field = Some(field);
        // Replacing the task restarts the receipt even on consecutive copies.
        let timer = cx.background_executor().timer(Duration::from_secs(2));
        self.expiry = Some(cx.spawn(async move |state, cx| {
            timer.await;
            let _ = state.update(cx, |feedback, cx| {
                feedback.field = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}
