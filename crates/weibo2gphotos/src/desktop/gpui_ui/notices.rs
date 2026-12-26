use gpui::{
    ClickEvent, Context, Empty, KeyDownEvent, Modifiers, Render, Role, ScrollHandle, Window, div,
    point, prelude::*, px, relative,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName,
    button::{Button, ButtonVariants},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};

use super::{
    Workspace,
    locale::{message, tr},
    theme::{card, language, paint_scope},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NoticeSource {
    General,
    Schedule,
    Credentials,
    Watch,
    Appearance,
    Diagnostics,
    Sync,
    Photos,
}

impl NoticeSource {
    const fn is_visible_in(self, workspace: Workspace) -> bool {
        match self {
            Self::General
            | Self::Schedule
            | Self::Credentials
            | Self::Watch
            | Self::Appearance
            | Self::Diagnostics => {
                matches!(workspace, Workspace::Settings)
            }
            Self::Sync => true,
            Self::Photos => matches!(workspace, Workspace::Photos),
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Schedule => "schedule",
            Self::Credentials => "credentials",
            Self::Watch => "watch",
            Self::Appearance => "appearance",
            Self::Diagnostics => "diagnostics",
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
    fn style(self, cx: &gpui::App) -> (IconName, gpui::Hsla) {
        match self {
            Self::Success => (IconName::CircleCheck, cx.theme().success),
            Self::Warning => (IconName::TriangleAlert, cx.theme().warning),
            Self::Error => (IconName::CircleX, cx.theme().danger),
        }
    }
}

/// Successful Studio commands need no provider prose or job IDs on the toast.
#[derive(Clone, Copy)]
pub(super) enum SyncAck {
    Started,
    FinishingBatch,
    StoppingMaintenance,
    ForceRequested,
}

impl SyncAck {
    fn label(self) -> &'static str {
        match self {
            Self::Started => tr("Sync started"),
            Self::FinishingBatch => tr("Graceful stop requested (completing in-flight batch)"),
            Self::StoppingMaintenance => tr("Stop requested for maintenance job"),
            Self::ForceRequested => tr("Force stop requested"),
        }
    }
}

pub(super) enum NoticeEvent {
    Show(NoticeSource, NoticeLevel, NoticeText),
    Clear(NoticeSource),
}

#[derive(Clone)]
pub(super) enum NoticeText {
    Verbatim(String),
    Label(&'static str),
    CredentialSaved(&'static str),
    CredentialCleared(&'static str),
    SyncAccepted(SyncAck),
    PhotoAction {
        kind: w2g_sync::maint::photo_actions::PhotoActionKind,
        applied: usize,
        skipped: usize,
        failed: usize,
        detail: Option<String>,
    },
}

impl From<&str> for NoticeText {
    fn from(text: &str) -> Self {
        Self::Verbatim(text.to_owned())
    }
}

impl From<String> for NoticeText {
    fn from(text: String) -> Self {
        Self::Verbatim(text)
    }
}

impl NoticeText {
    fn text(&self) -> String {
        match self {
            Self::Verbatim(text) => text.clone(),
            Self::Label(key) => tr(key).to_owned(),
            Self::CredentialSaved(service) => message("Saved {} credential.", &[service]),
            Self::CredentialCleared(service) => {
                message("Cleared {} credential from this computer.", &[service])
            }
            Self::SyncAccepted(ack) => ack.label().to_owned(),
            Self::PhotoAction {
                kind,
                applied,
                skipped,
                failed,
                detail,
            } => {
                use w2g_sync::maint::photo_actions::PhotoActionKind;
                let mut text = if *kind == PhotoActionKind::Restore {
                    if *applied == 0 {
                        message(
                            "No restore request was confirmed. {} skipped, {} failed.",
                            &[skipped, failed],
                        )
                    } else {
                        message(
                            "Google Photos accepted restore batches without confirming individual photos. Selected entries: {} in accepted batches; {} skipped; {} failed.",
                            &[applied, skipped, failed],
                        )
                    }
                } else {
                    rust_i18n::t!(
                        "app.photos.action_receipt",
                        locale = language().locale_id(),
                        action = tr(kind.display_label()),
                        applied = applied,
                        skipped = skipped,
                        failed = failed
                    )
                    .into_owned()
                };
                if let Some(detail) = detail {
                    text.push_str(" • ");
                    text.push_str(detail);
                }
                text
            }
        }
    }
}

struct Notice {
    source: NoticeSource,
    level: NoticeLevel,
    message: NoticeText,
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
        let (source, level, message) = match event {
            NoticeEvent::Show(source, level, text) => (*source, *level, text.clone()),
            NoticeEvent::Clear(source) => {
                self.dismiss(*source);
                return;
            }
        };
        self.dismiss(source);
        self.next_id = self.next_id.wrapping_add(1);
        self.active.insert(
            0,
            Notice {
                source,
                level,
                message,
                id: self.next_id,
            },
        );
        self.scroll.set_offset(gpui::Point::default());
    }

    fn dismiss(&mut self, source: NoticeSource) {
        self.active.retain(|notice| notice.source != source);
    }

    fn page_settings(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if event.keystroke.modifiers != Modifiers::default() {
            return;
        }
        let page = self.scroll.bounds().size.height;
        let delta = match event.keystroke.key.as_str() {
            "pageup" => page,
            "pagedown" => -page,
            _ => return,
        };
        let offset = self.scroll.offset();
        let y = (offset.y + delta).clamp(-self.scroll.max_offset().y, px(0.));
        if y != offset.y {
            self.scroll.set_offset(point(offset.x, y));
            window.refresh();
        }
        cx.stop_propagation();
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
        let in_settings = self.workspace == Workspace::Settings;
        // Settings successes should not bury a global Sync failure.
        let priority = if in_settings {
            self.visible().find(|notice| {
                matches!(
                    (notice.source, notice.level),
                    (NoticeSource::Sync, NoticeLevel::Error)
                )
            })
        } else {
            None
        };
        let priority_id = priority.map(|notice| notice.id);
        let mut visible = priority
            .into_iter()
            .chain(
                self.visible()
                    .filter(|notice| Some(notice.id) != priority_id),
            )
            .peekable();
        if visible.peek().is_none() {
            return Empty.into_any_element();
        }
        let _palette = paint_scope(cx);
        let focus_accent = cx.theme().primary;
        // Kit window notifications paint above dialogs. Mount this host within
        // Studio instead: above the Photos pager, or below the Settings pane.
        let host = v_flex()
            .id("studio-notices")
            .debug_selector(|| "studio-notices".to_owned())
            // Stop pointer input at the scroll viewport, not at its cards,
            // so the host receives wheel events before they reach the workspace.
            .occlude()
            .when_else(
                in_settings,
                |host| {
                    host.w_full()
                        .max_h_full()
                        .pr_3()
                        .overflow_x_hidden()
                        .focusable()
                        .tab_stop(true)
                        .role(Role::Region)
                        .aria_label(tr("Settings notifications"))
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .focus_visible(move |style| style.border_color(focus_accent))
                        .on_key_down(cx.listener(Self::page_settings))
                },
                |host| {
                    host.absolute()
                        .bottom_3()
                        .right_3()
                        .w(px(412.))
                        .max_w(relative(0.9))
                        .max_h(relative(0.7))
                },
            )
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .gap_2()
            .children(visible.map(|notice| notice.render(in_settings, cx)));
        if in_settings {
            // The scrollbar is a sibling, outside of the scrolled content.
            div()
                .w_full()
                .h_16()
                .flex_none()
                .relative()
                .flex()
                .flex_col()
                .child(host)
                .vertical_scrollbar(&self.scroll)
                .into_any_element()
        } else {
            host.into_any_element()
        }
    }
}

impl Notice {
    fn render(&self, compact: bool, cx: &Context<'_, Notices>) -> impl IntoElement {
        let source = self.source;
        let key = source.id();
        let (icon, color) = self.level.style(cx);
        let message = gpui::SharedString::from(self.message.text());
        card(cx)
            .id(("studio-notice", self.id))
            .debug_selector(move || format!("studio-notice-{key}"))
            .shadow_md()
            .when(compact, |card| card.w_full().min_w_0().p_2())
            .flex_none()
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(Icon::new(icon).size_4().text_color(color))
                    .child(
                        div()
                            .id("message")
                            .debug_selector(move || format!("studio-notice-message-{key}"))
                            .role(Role::Status)
                            .aria_label(message.clone())
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .child(message),
                    )
                    .child(
                        Button::new(("dismiss-studio-notice", self.id))
                            .ghost()
                            .when_else(
                                compact,
                                |button| button.icon(IconName::Close).tooltip(tr("Dismiss")),
                                |button| button.label(tr("Dismiss")),
                            )
                            .debug_selector(move || format!("dismiss-studio-notice-{key}"))
                            .on_click(cx.listener(
                                move |notices, event: &ClickEvent, window, cx| {
                                    if compact && event.is_keyboard() {
                                        // Leave focus on a surviving control before removing this one.
                                        window.focus_prev(cx);
                                        if notices.visible().count() == 1 {
                                            window.focus_prev(cx);
                                        }
                                    }
                                    notices.dismiss(source);
                                    cx.notify();
                                },
                            )),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn accepted_sync_updates_its_visible_language_without_repeating_the_command(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::{
            locale,
            preferences::{Language, Style},
            theme,
        };
        let _guard = locale::lock_component_locale_for_test();
        cx.update(gpui_component::init);
        let (notices, cx) = cx.add_window_view(|_, _| Notices::default());
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        notices.update(cx, |notices, cx| {
            notices.update(&NoticeEvent::Show(
                NoticeSource::Sync,
                NoticeLevel::Success,
                NoticeText::SyncAccepted(SyncAck::FinishingBatch),
            ));
            cx.notify();
        });
        for (language, label) in [
            (
                Language::En,
                "Graceful stop requested (completing in-flight batch)",
            ),
            (
                Language::Vi,
                "Đã yêu cầu dừng đồng bộ sau khi hoàn tất lô hiện tại",
            ),
        ] {
            let tree = cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = language;
                theme::update(app, style, window.appearance());
                window.refresh();
                window.draw(app).clear(app);
                window.debug_a11y_tree_json()
            });
            assert!(tree.is_some_and(|tree| tree.contains(label)), "{label}");
        }
        notices.read_with(cx, |notices, _| assert_eq!(notices.active.len(), 1));
    }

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
                .map(|n| n.message.text())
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
                .map(|n| n.message.text())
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
