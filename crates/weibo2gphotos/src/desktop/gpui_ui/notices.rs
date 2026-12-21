use gpui::{Context, Empty, Render, Role, ScrollHandle, Window, div, prelude::*, px, relative};
use gpui_component::{
    Icon, IconName,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};

use super::{
    Workspace,
    locale::tr,
    theme::{Tone, card, paint_scope, tone},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NoticeSource {
    Sync,
    Photos,
}

impl NoticeSource {
    const fn is_visible_in(self, workspace: Workspace) -> bool {
        match self {
            Self::Sync => true,
            Self::Photos => matches!(workspace, Workspace::Photos),
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Photos => "photos",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum NoticeLevel {
    Success,
    Warning,
    Error,
}

impl NoticeLevel {
    const fn style(self) -> (IconName, Tone) {
        match self {
            Self::Success => (IconName::CircleCheck, Tone::Success),
            Self::Warning => (IconName::TriangleAlert, Tone::Warning),
            Self::Error => (IconName::CircleX, Tone::Danger),
        }
    }
}

pub(super) enum NoticeEvent {
    Show(NoticeSource, NoticeLevel, String),
    Clear(NoticeSource),
}

struct Notice {
    source: NoticeSource,
    level: NoticeLevel,
    message: String,
    id: u64,
}

#[derive(Default)]
pub(super) struct Notices {
    active: Vec<Notice>,
    next_id: u64,
    scroll: ScrollHandle,
    workspace: Workspace,
}

impl Notices {
    pub(super) fn set_workspace(&mut self, workspace: Workspace, cx: &mut Context<'_, Self>) {
        if self.workspace != workspace {
            self.workspace = workspace;
            self.scroll.set_offset(gpui::Point::default());
            cx.notify();
        }
    }

    fn visible(&self) -> impl Iterator<Item = &Notice> {
        self.active
            .iter()
            .filter(|notice| notice.source.is_visible_in(self.workspace))
    }

    pub(super) fn update(&mut self, event: &NoticeEvent) {
        match event {
            NoticeEvent::Show(source, level, message) => {
                self.dismiss(*source);
                self.next_id = self.next_id.wrapping_add(1);
                self.active.insert(
                    0,
                    Notice {
                        source: *source,
                        level: *level,
                        message: message.clone(),
                        id: self.next_id,
                    },
                );
                self.scroll.set_offset(gpui::Point::default());
            }
            NoticeEvent::Clear(source) => self.dismiss(*source),
        }
    }

    fn dismiss(&mut self, source: NoticeSource) {
        self.active.retain(|notice| notice.source != source);
    }

    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    pub(super) fn test_scroll_handle(&self) -> ScrollHandle {
        self.scroll.clone()
    }
}

impl Render for Notices {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Project visible sources without consuming a notice. Photo outcomes
        // can contain private library details and stay inside Photos.
        let mut visible = self.visible().peekable();
        if visible.peek().is_none() {
            return Empty.into_any_element();
        }
        let _palette = paint_scope(cx);
        // Kit window notifications paint above dialogs. Mount this host within
        // Studio instead, or within the Photos body above its separate pager.
        v_flex()
            .id("studio-notices")
            .debug_selector(|| "studio-notices".to_owned())
            // Stop pointer input at the scroll viewport, not at its cards,
            // so the host receives wheel events before they reach the workspace.
            .occlude()
            .absolute()
            .bottom_3()
            .right_3()
            .w(px(412.))
            .max_w(relative(0.9))
            .max_h(relative(0.7))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .gap_2()
            .children(visible.map(|notice| notice.render(cx)))
            .into_any_element()
    }
}

impl Notice {
    fn render(&self, cx: &Context<'_, Notices>) -> impl IntoElement {
        let source = self.source;
        let key = source.id();
        let (icon, color) = self.level.style();
        card()
            .id(("studio-notice", self.id))
            .debug_selector(move || format!("studio-notice-{key}"))
            .shadow_md()
            .flex_none()
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(Icon::new(icon).size_4().text_color(tone(color)))
                    .child(
                        div()
                            .id("message")
                            .role(Role::Status)
                            .aria_label(self.message.clone())
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .child(self.message.clone()),
                    )
                    .child(
                        Button::new(("dismiss-studio-notice", self.id))
                            .ghost()
                            .label(tr("Dismiss"))
                            .debug_selector(move || format!("dismiss-studio-notice-{key}"))
                            .on_click(cx.listener(move |notices, _, _, cx| {
                                notices.dismiss(source);
                                cx.notify();
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_notice_replaces_only_its_source_and_dismissals_are_independent() {
        let mut notices = Notices::default();
        notices.update(&NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Success,
            "Started".into(),
        ));
        notices.update(&NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Warning,
            "Skipped photo".into(),
        ));
        assert_eq!(
            notices
                .active
                .iter()
                .map(|n| n.message.as_str())
                .collect::<Vec<_>>(),
            ["Skipped photo", "Started"]
        );
        let photos_id = notices.active[0].id;

        notices.update(&NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Error,
            "Could not stop".into(),
        ));
        assert_eq!(
            notices
                .active
                .iter()
                .map(|n| n.message.as_str())
                .collect::<Vec<_>>(),
            ["Could not stop", "Skipped photo"]
        );
        assert_eq!(
            notices.active[1].id, photos_id,
            "unrelated updates must keep the announcement identity"
        );
        notices.dismiss(NoticeSource::Sync);
        assert_eq!(notices.active.len(), 1);
        assert_eq!(notices.active[0].id, photos_id);
    }
}
