use std::{cell::Cell, rc::Rc};

use gpui::{
    Anchor, Context, Display, Empty, FocusHandle, Modifiers, Role, ScrollHandle, Window, div,
    point, prelude::*, px, rems,
};
use gpui_component::{
    ActiveTheme, Icon, IconName, Root, Sizable as _, WindowExt,
    button::{Button, ButtonVariants as _},
    h_flex,
    notification::{Notification, NotificationDelivery},
    scroll::ScrollableElement,
};

use crate::{
    input::modal_open,
    locale::{message, tr},
    motion::HoverIconExt as _,
    route::Workspace,
    theme::language,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeSource {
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
    const fn workspace(self) -> Option<Workspace> {
        match self {
            Self::General
            | Self::Schedule
            | Self::Credentials
            | Self::Watch
            | Self::Appearance
            | Self::Diagnostics => Some(Workspace::Settings),
            Self::Sync => None,
            Self::Photos => Some(Workspace::Photos),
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

#[derive(Clone, Copy, Debug)]
pub enum NoticeLevel {
    Success,
    Warning,
    Error,
}

/// Successful Studio commands need no provider prose or job IDs on the toast.
#[derive(Clone, Copy, Debug)]
pub enum SyncAck {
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

#[derive(Debug)]
pub enum NoticeEvent {
    Show(NoticeSource, NoticeLevel, NoticeText),
    Clear(NoticeSource),
}

#[derive(Clone, Debug)]
pub enum NoticeText {
    Verbatim(String),
    Label(&'static str),
    CredentialSaved(&'static str),
    CredentialCleared(&'static str),
    SyncAccepted(SyncAck),
    PhotoCheckpointFailure {
        recorded: usize,
        unrecorded: usize,
        failed_other: usize,
        skipped: usize,
        detail: Option<String>,
    },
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
            Self::PhotoCheckpointFailure {
                recorded,
                unrecorded,
                failed_other,
                skipped,
                detail,
            } => {
                let mut text = message(
                    "Google Photos acknowledged the batch, but the local checkpoint failed. Individual remote changes are unconfirmed. Selected entries in this batch: {}; recorded earlier: {}; other failures: {}; skipped: {}. Check Google Photos and the local library before retrying.",
                    &[unrecorded, recorded, failed_other, skipped],
                );
                if let Some(detail) = detail {
                    text.push_str(" • ");
                    text.push_str(detail);
                }
                text
            }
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

/// All Studio notifications use this private ID namespace in the Kit window.
struct NoticeTag;

struct Notice {
    source: NoticeSource,
    level: NoticeLevel,
    message: NoticeText,
    mounted: Option<Projection>,
}

struct Projection {
    // One flag per projection, not per source: a previous Kit notification may
    // still be painting its exit transition when a new one replaces it.
    visible: Rc<Cell<bool>>,
    dismiss_focus: FocusHandle,
    message_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    message_scroll: ScrollHandle,
}

/// Stable identity of a focused receipt control, independent of its mounted toast.
#[derive(Clone, Copy, Debug)]
pub struct NoticeFocus {
    source: NoticeSource,
    control: NoticeControl,
}

#[derive(Clone, Copy, Debug)]
enum NoticeControl {
    Message,
    Dismiss,
}

#[derive(Default)]
pub struct Notices {
    active: Vec<Notice>,
    workspace: Workspace,
    suspended: bool,
    overlay_subscription: Option<gpui::Subscription>,
    workspace_focus: Option<FocusHandle>,
}

impl std::fmt::Debug for Notices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notices")
            .field("active_count", &self.active.len())
            .field("workspace", &self.workspace)
            .field("suspended", &self.suspended)
            .finish_non_exhaustive()
    }
}

impl Notices {
    #[must_use]
    pub fn new(workspace_focus: FocusHandle) -> Self {
        Self {
            workspace_focus: Some(workspace_focus),
            ..Self::default()
        }
    }

    pub fn project(
        &mut self,
        workspace: Workspace,
        suspended: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let left_settings = self.workspace == Workspace::Settings && workspace != self.workspace;
        self.workspace = workspace;
        self.suspended = suspended;
        self.reconcile(window, cx);
        // Only an actual departure consumes Settings receipts. A completion
        // delivered while away still gets its first showing on return.
        if left_settings {
            self.active
                .retain(|notice| notice.source.workspace() != Some(Workspace::Settings));
        }
    }

    pub fn update(&mut self, event: &NoticeEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        match event {
            NoticeEvent::Clear(source) => self.dismiss(*source, window, cx),
            NoticeEvent::Show(source, level, message) => {
                self.dismiss(*source, window, cx);
                self.active.insert(
                    0,
                    Notice {
                        source: *source,
                        level: *level,
                        message: message.clone(),
                        mounted: None,
                    },
                );
                self.reconcile(window, cx);
            }
        }
    }

    #[must_use]
    pub fn focused_control(&self, window: &Window) -> Option<NoticeFocus> {
        self.active.iter().find_map(|notice| {
            let projection = notice.mounted.as_ref()?;
            let control = if projection.dismiss_focus.is_focused(window) {
                NoticeControl::Dismiss
            } else if projection.message_focus.is_focused(window) {
                NoticeControl::Message
            } else {
                return None;
            };
            Some(NoticeFocus {
                source: notice.source,
                control,
            })
        })
    }

    #[must_use]
    pub fn focus_for(&self, focus: NoticeFocus) -> Option<FocusHandle> {
        let projection = self
            .active
            .iter()
            .find(|notice| notice.source == focus.source)?
            .mounted
            .as_ref()?;
        Some(match focus.control {
            NoticeControl::Message => projection.message_focus.clone(),
            NoticeControl::Dismiss => projection.dismiss_focus.clone(),
        })
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn test_dismiss_focus(&self, source: NoticeSource) -> Option<FocusHandle> {
        self.focus_for(NoticeFocus {
            source,
            control: NoticeControl::Dismiss,
        })
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn test_message_focus(&self, source: NoticeSource) -> Option<FocusHandle> {
        self.focus_for(NoticeFocus {
            source,
            control: NoticeControl::Message,
        })
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn test_message_scroll(&self, source: NoticeSource) -> Option<ScrollHandle> {
        Some(
            self.active
                .iter()
                .find(|notice| notice.source == source)?
                .mounted
                .as_ref()?
                .message_scroll
                .clone(),
        )
    }

    fn dismiss(&mut self, source: NoticeSource, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self
            .active
            .iter()
            .filter(|notice| notice.source == source)
            .any(|notice| {
                notice.mounted.as_ref().is_some_and(|projection| {
                    projection.dismiss_focus.is_focused(window)
                        || projection.message_focus.is_focused(window)
                })
            })
        {
            // A Kit stack may disappear after its last receipt. Focus a
            // surviving workspace node, not a retiring stack or toast.
            if let Some(focus) = &self.workspace_focus {
                focus.focus(window, cx);
            } else {
                window.focus_prev(cx);
            }
        }
        self.active.retain_mut(|notice| {
            if notice.source != source {
                return true;
            }
            notice.unmount(window, cx);
            false
        });
    }

    fn reconcile(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.active.is_empty() {
            return;
        }
        // Kit forwards dialog and sheet changes to Root, including sign-in
        // dialogs opened outside the shell. Hiding content alone leaves its timer running.
        if self.overlay_subscription.is_none()
            && let Some(root) = window.root::<Root>().flatten()
        {
            self.overlay_subscription =
                Some(cx.observe_in(&root, window, |notices, _, window, cx| {
                    notices.reconcile(window, cx);
                }));
        }
        let suspended = self.suspended || modal_open(window, cx);
        let owner = cx.weak_entity();
        let visible = |notice: &Notice| {
            !suspended
                && notice
                    .source
                    .workspace()
                    .is_none_or(|page| page == self.workspace)
        };
        for notice in &mut self.active {
            if !visible(notice) {
                notice.unmount(window, cx);
            }
        }
        // Open older entries first; the newest receipt is the front toast in
        // Kit's stack. Re-entering a workspace never replays a backend command.
        for notice in self.active.iter_mut().rev() {
            if !visible(notice) || notice.mounted.is_some() {
                continue;
            }
            notice.mount(owner.clone(), window, cx);
        }
    }
}

impl Notice {
    fn mount(
        &mut self,
        owner: gpui::WeakEntity<Notices>,
        window: &mut Window,
        cx: &mut Context<'_, Notices>,
    ) {
        let source = self.source;
        let key = source.id();
        let visible = Rc::new(Cell::new(true));
        let content_visible = Rc::clone(&visible);
        let close_visible = Rc::clone(&visible);
        let dismiss_focus = cx.focus_handle().tab_stop(true);
        let action_focus = dismiss_focus.clone();
        let message_focus = cx.focus_handle().tab_stop(true);
        let content_focus = message_focus.clone();
        let scroll = ScrollHandle::default();
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let test_scroll = scroll.clone();
        let text = self.message.clone();
        let level = self.level;
        let dismiss = move |window: &mut Window, cx: &mut gpui::App| {
            // An old exit callback must not dismiss a newer receipt with the same key.
            if close_visible.get() {
                let _ = owner.update(cx, |notices, cx| notices.dismiss(source, window, cx));
            }
        };
        // Kit reserves a line even for an empty message. Keep all three columns
        // in one content row so they align and can be redacted together.
        let notification = Notification::new()
            .id1::<NoticeTag>(key)
            .delivery(NotificationDelivery::InApp)
            .placement(if source == NoticeSource::Sync {
                Anchor::TopRight
            } else {
                Anchor::BottomRight
            })
            .autohide(
                source.workspace() == Some(Workspace::Settings)
                    && matches!(level, NoticeLevel::Success),
            )
            .closable(false)
            .on_close(dismiss.clone())
            .p_0()
            .content(move |note, window, cx| {
                let _locale = super::theme::paint_scope(cx);
                // Redact even the first frame of an overlay, before the observer runs.
                let visible = content_visible.get() && !modal_open(window, cx);
                note.style().display = Some(if visible {
                    Display::Flex
                } else {
                    Display::None
                });
                // Kit owns the toast's exit. Never keep a hidden receipt or its
                // accessibility label mounted for the sake of a content fade.
                if !visible {
                    return Empty.into_any_element();
                }
                let page_scroll = scroll.clone();
                let ring = cx.theme().ring;
                let message = gpui::SharedString::from(text.text());
                let (icon, color) = match level {
                    NoticeLevel::Success => (IconName::CircleCheck, cx.theme().success),
                    NoticeLevel::Warning => (IconName::TriangleAlert, cx.theme().warning),
                    NoticeLevel::Error => (IconName::CircleX, cx.theme().danger),
                };
                let dismiss = dismiss.clone();
                h_flex()
                    .id(gpui::SharedString::from(format!("studio-notice-{key}")))
                    .debug_selector(move || format!("studio-notice-{key}"))
                    .w_full()
                    .min_w_0()
                    .pl_3()
                    .pr_2()
                    .py_2()
                    .gap_2()
                    .text_sm()
                    .line_height(rems(1.25))
                    .text_color(cx.theme().popover_foreground)
                    .child(Icon::new(icon).size_4().flex_none().text_color(color))
                    .child(
                        div()
                            .id("message")
                            .debug_selector(move || format!("studio-notice-message-{key}"))
                            .role(Role::Status)
                            .aria_label(message.clone())
                            .flex_1()
                            .min_w_0()
                            .track_focus(&content_focus)
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .focus_visible(move |style| style.border_color(ring))
                            .on_key_down(move |event, window, cx| {
                                if event.keystroke.modifiers != Modifiers::none() {
                                    return;
                                }
                                let height = page_scroll.bounds().size.height;
                                let delta = match event.keystroke.key.as_str() {
                                    "pageup" => height,
                                    "pagedown" => -height,
                                    _ => return,
                                };
                                let offset = page_scroll.offset();
                                page_scroll.set_offset(point(
                                    offset.x,
                                    (offset.y + delta).clamp(-page_scroll.max_offset().y, px(0.)),
                                ));
                                window.refresh();
                                cx.stop_propagation();
                            })
                            // Keep the focus border outside the scrollbar's measured viewport.
                            .child(
                                div()
                                    .id("body")
                                    .max_h(rems(8.))
                                    .overflow_y_scroll()
                                    .track_scroll(&scroll)
                                    .child(div().pr_3().child(message))
                                    .vertical_scrollbar(&scroll),
                            ),
                    )
                    .child(
                        Button::new(gpui::SharedString::from(format!(
                            "dismiss-studio-notice-{key}"
                        )))
                        .debug_selector(move || format!("dismiss-studio-notice-{key}"))
                        .track_focus(&action_focus)
                        .ghost()
                        .small()
                        .icon_tooltip(tr("Dismiss"))
                        .accessibility_label(tr("Dismiss"))
                        .on_click(move |_, window, cx| {
                            if !modal_open(window, cx) {
                                dismiss(window, cx);
                            }
                        })
                        .hover_icon(IconName::Close),
                    )
                    .into_any_element()
            });
        self.mounted = Some(Projection {
            visible,
            dismiss_focus,
            message_focus,
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            message_scroll: test_scroll,
        });
        window.push_notification(notification, cx);
    }

    fn unmount(&mut self, window: &mut Window, cx: &mut Context<'_, Notices>) {
        if let Some(projection) = self.mounted.take() {
            projection.visible.set(false);
            window.remove_notification1::<NoticeTag>(self.source.id(), cx);
        }
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod ui_tests {
    use super::*;
    use crate::{
        locale,
        preferences::{Language, Style},
        theme,
    };
    use gpui::{Entity, Render, TestAppContext, VisualTestContext};

    struct Harness {
        notices: Entity<Notices>,
        focus: FocusHandle,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            div()
                .id("notice-harness")
                .size_full()
                .track_focus(&self.focus)
        }
    }

    fn mount(cx: &mut TestAppContext) -> Option<(Entity<Notices>, &mut VisualTestContext)> {
        cx.update(gpui_component::init);
        let (root, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            let notices = cx.new(|_| Notices::new(focus.clone()));
            let view = cx.new(|_| Harness { notices, focus });
            Root::new(view, window, cx)
        });
        let notices = root.read_with(cx, |root, app| {
            root.view()
                .clone()
                .downcast::<Harness>()
                .ok()
                .map(|view| view.read(app).notices.clone())
        })?;
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        Some((notices, cx))
    }

    fn update_notices<R>(
        notices: &Entity<Notices>,
        cx: &mut VisualTestContext,
        f: impl FnOnce(&mut Notices, &mut Window, &mut Context<'_, Notices>) -> R,
    ) -> R {
        notices.update_in(cx, f)
    }

    #[gpui::test]
    fn accepted_sync_updates_its_visible_language_without_repeating_the_command(
        cx: &mut TestAppContext,
    ) {
        let _guard = locale::lock_component_locale_for_test();
        let (notices, cx) = mount(cx).expect("mount a real Kit receipt fixture");
        update_notices(&notices, cx, |notices, window, cx| {
            notices.update(
                &NoticeEvent::Show(
                    NoticeSource::Sync,
                    NoticeLevel::Success,
                    NoticeText::SyncAccepted(SyncAck::FinishingBatch),
                ),
                window,
                cx,
            );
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

    #[gpui::test]
    fn unrelated_kit_dialog_hides_existing_and_late_receipts_before_the_first_frame(
        cx: &mut TestAppContext,
    ) {
        let (notices, cx) = mount(cx).expect("mount a real Kit receipt fixture");
        update_notices(&notices, cx, |notices, window, cx| {
            notices.project(Workspace::Settings, false, window, cx);
            notices.update(
                &NoticeEvent::Show(
                    NoticeSource::Diagnostics,
                    NoticeLevel::Warning,
                    "private synthetic diagnostic".into(),
                ),
                window,
                cx,
            );
        });
        let tree = |cx: &mut VisualTestContext| {
            cx.update(|window, app| {
                window.draw(app).clear(app);
                window.debug_a11y_tree_json().unwrap()
            })
        };
        assert!(tree(cx).contains("private synthetic diagnostic"));
        let id = cx.update(|window, app| {
            window.open_dialog(app, |dialog, _, _| {
                dialog
                    .title("Independent modal fixture")
                    .entrance(gpui_component::dialog::DialogEntrance::None)
            })
        });
        assert!(!tree(cx).contains("private synthetic diagnostic"));
        update_notices(&notices, cx, |notices, window, cx| {
            notices.update(
                &NoticeEvent::Show(
                    NoticeSource::Diagnostics,
                    NoticeLevel::Success,
                    "private late result".into(),
                ),
                window,
                cx,
            );
        });
        assert!(!tree(cx).contains("private late result"));
        assert!(
            cx.debug_bounds("studio-notice-diagnostics")
                .is_none_or(|bounds| bounds.size.height == px(0.))
        );
        let advance = |cx: &mut VisualTestContext, seconds| {
            cx.background_executor
                .advance_clock(std::time::Duration::from_secs(seconds));
            cx.update(Window::simulate_next_frame);
            cx.run_until_parked();
        };
        advance(cx, 6);
        assert!(!tree(cx).contains("private late result"));
        cx.update(|window, app| window.close_dialog_by_id(id, app));
        let screen = tree(cx);
        assert!(screen.contains("private late result"));
        assert!(!screen.contains("private synthetic diagnostic"));
        advance(cx, 4);
        assert!(tree(cx).contains("private late result"));
        advance(cx, 2);
        assert!(!tree(cx).contains("private late result"));
    }

    #[gpui::test]
    fn newest_notice_replaces_only_its_source_and_dismissals_are_independent(
        cx: &mut TestAppContext,
    ) {
        let (notices, cx) = mount(cx).expect("mount a real Kit receipt fixture");
        update_notices(&notices, cx, |notices, window, cx| {
            notices.project(Workspace::Photos, false, window, cx);
            notices.update(
                &NoticeEvent::Show(NoticeSource::Sync, NoticeLevel::Success, "Started".into()),
                window,
                cx,
            );
            notices.update(
                &NoticeEvent::Show(
                    NoticeSource::Photos,
                    NoticeLevel::Warning,
                    "Skipped photo".into(),
                ),
                window,
                cx,
            );
            let previous = Rc::clone(&notices.active[0].mounted.as_ref().unwrap().visible);
            notices.update(
                &NoticeEvent::Show(
                    NoticeSource::Sync,
                    NoticeLevel::Error,
                    "Could not stop".into(),
                ),
                window,
                cx,
            );
            assert_eq!(
                notices
                    .active
                    .iter()
                    .map(|n| n.message.text())
                    .collect::<Vec<_>>(),
                ["Could not stop", "Skipped photo"]
            );
            assert!(Rc::ptr_eq(
                &notices.active[1].mounted.as_ref().unwrap().visible,
                &previous
            ));
            notices.update(&NoticeEvent::Clear(NoticeSource::Sync), window, cx);
            assert_eq!(notices.active.len(), 1);
            assert!(previous.get());
            // Redaction is synchronous, before the next Kit render or its exit animation.
            notices.project(Workspace::Dashboard, false, window, cx);
            assert!(!previous.get());
            assert_eq!(notices.active.len(), 1);
            notices.project(Workspace::Photos, false, window, cx);
            assert!(notices.active[0].mounted.as_ref().unwrap().visible.get());
            assert!(!previous.get());
        });
    }
}
