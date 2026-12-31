use std::{cell::Cell, rc::Rc};

use gpui::{
    Context, Display, Empty, FocusHandle, Modifiers, Role, ScrollHandle, Window, div, point,
    prelude::*, px, rems,
};
use gpui_component::{
    ActiveTheme, Icon, IconName, Root, WindowExt,
    button::Button,
    h_flex,
    notification::{Notification, NotificationDelivery},
    scroll::ScrollableElement,
    v_flex,
};

use crate::{
    input::modal_open,
    locale::{message, tr},
    motion::HoverIconExt as _,
    route::{ToggleLauncher, Workspace},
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
    waiting: Rc<Cell<usize>>,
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
        let departed_receipt = (self.workspace == Workspace::Settings
            && workspace != self.workspace)
            .then(|| {
                self.active
                    .iter()
                    .find(|notice| {
                        notice.source.workspace() == Some(Workspace::Settings)
                            && notice.mounted.is_some()
                    })
                    .map(|notice| notice.source)
            })
            .flatten();
        self.workspace = workspace;
        self.suspended = suspended;
        self.reconcile(window, cx);
        // Departing Settings consumes the displayed receipt, not undelivered
        // queued or redacted completions. Capture it before reconcile unmounts
        // the projection, so those completions still show on return.
        if let Some(source) = departed_receipt {
            self.active.retain(|notice| notice.source != source);
        }
    }

    pub fn update(&mut self, event: &NoticeEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        match event {
            NoticeEvent::Clear(source) => self.dismiss(*source, window, cx),
            NoticeEvent::Show(source, level, message) => {
                self.remove(*source, window, cx);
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
        self.remove(source, window, cx);
        self.reconcile(window, cx);
    }

    fn focus_workspace(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // A Kit toast may disappear after its last receipt. Focus a
        // surviving workspace node, not a retiring stack or toast.
        if let Some(focus) = &self.workspace_focus {
            focus.focus(window, cx);
        } else {
            window.focus_prev(cx);
        }
    }

    fn remove(&mut self, source: NoticeSource, window: &mut Window, cx: &mut Context<'_, Self>) {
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
            self.focus_workspace(window, cx);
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
        // Kit expands every stacked card on hover/focus; the expanded stack
        // has no scrolling viewport. Project only one card so even the
        // compact window keeps its complete message and Dismiss reachable.
        // Pending receipts retain their original source and don't auto-hide
        // until displayed. Higher severity (then global Sync) wins; within
        // equal priority retain the mounted card or show the oldest first.
        let chosen = self
            .active
            .iter()
            .filter(|notice| visible(notice))
            .max_by_key(|notice| (notice.priority(), notice.mounted.is_some()))
            .map(|notice| notice.source);
        let waiting = self
            .active
            .iter()
            .filter(|notice| visible(notice))
            .count()
            .saturating_sub(1);
        if let Some(focused) = self.focused_control(window)
            && chosen != Some(focused.source)
            && self
                .active
                .iter()
                .any(|notice| notice.source == focused.source && visible(notice))
        {
            // A more urgent receipt preempted this one in the same workspace.
            self.focus_workspace(window, cx);
        }
        for notice in &mut self.active {
            if chosen != Some(notice.source) {
                notice.unmount(window, cx);
            } else if let Some(projection) = &notice.mounted {
                if projection.waiting.replace(waiting) != waiting {
                    window.refresh();
                }
            } else {
                notice.mount(
                    owner.clone(),
                    self.workspace_focus.clone(),
                    waiting,
                    window,
                    cx,
                );
            }
        }
    }
}

impl Notice {
    fn priority(&self) -> (u8, bool) {
        let severity = match self.level {
            NoticeLevel::Success => 0,
            NoticeLevel::Warning => 1,
            NoticeLevel::Error => 2,
        };
        (severity, self.source == NoticeSource::Sync)
    }

    fn mount(
        &mut self,
        owner: gpui::WeakEntity<Notices>,
        workspace_focus: Option<FocusHandle>,
        waiting: usize,
        window: &mut Window,
        cx: &mut Context<'_, Notices>,
    ) {
        let source = self.source;
        let key = source.id();
        let visible = Rc::new(Cell::new(true));
        let content_visible = Rc::clone(&visible);
        let close_visible = Rc::clone(&visible);
        let waiting = Rc::new(Cell::new(waiting));
        let pending = Rc::clone(&waiting);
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
                let receipt_text = gpui::SharedString::from(text.text());
                let (icon, color) = match level {
                    NoticeLevel::Success => (IconName::CircleCheck, cx.theme().success),
                    NoticeLevel::Warning => (IconName::TriangleAlert, cx.theme().warning),
                    NoticeLevel::Error => (IconName::CircleX, cx.theme().danger),
                };
                let dismiss = dismiss.clone();
                let rem = cx.theme().font_size;
                let margins = &cx.theme().notification.margins;
                // Reserve the actual top runway, footer/Photos controls and
                // card padding even for very long provider messages.
                let body_height = (window.fully_visible_bounds().size.height
                    - margins.top
                    - margins.bottom
                    - rem * 2.)
                    .max(px(0.))
                    .min(rem * 8.);
                h_flex()
                    .id(gpui::SharedString::from(format!("studio-notice-{key}")))
                    .debug_selector(move || format!("studio-notice-{key}"))
                    .when_some(workspace_focus.clone(), |row, workspace| {
                        let shortcut_visible = Rc::clone(&content_visible);
                        // Kit mounts receipts outside Studio's key context.
                        // Route the typed launcher action to the shell without
                        // changing focus, so it can restore this receipt on Esc.
                        row.key_context("StudioNotice").on_action(
                            move |_: &ToggleLauncher, window, cx| {
                                if shortcut_visible.get() && !modal_open(window, cx) {
                                    workspace.dispatch_action(&ToggleLauncher, window, cx);
                                }
                            },
                        )
                    })
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_3()
                    .gap_3()
                    .text_base()
                    .line_height(rems(1.4))
                    .text_color(cx.theme().popover_foreground)
                    .child(Icon::new(icon).size_5().flex_none().text_color(color))
                    .child(
                        div()
                            .id("message")
                            .debug_selector(move || format!("studio-notice-message-{key}"))
                            .role(Role::Status)
                            .aria_label(receipt_text.clone())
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
                                    .max_h(body_height)
                                    .overflow_y_scroll()
                                    .track_scroll(&scroll)
                                    .child(div().pr_3().child(receipt_text))
                                    .vertical_scrollbar(&scroll),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new(gpui::SharedString::from(format!(
                                    "dismiss-studio-notice-{key}"
                                )))
                                .debug_selector(move || format!("dismiss-studio-notice-{key}"))
                                .track_focus(&action_focus)
                                .outline()
                                .label(tr("Dismiss"))
                                .accessibility_label(tr("Dismiss"))
                                .on_click(move |_, window, cx| {
                                    if !modal_open(window, cx) {
                                        dismiss(window, cx);
                                    }
                                })
                                .hover_icon(IconName::Close),
                            )
                            .when(pending.get() > 0, |actions| {
                                let count = pending.get();
                                let label = message(
                                    if count == 1 {
                                        "{} more notification"
                                    } else {
                                        "{} more notifications"
                                    },
                                    &[&count],
                                );
                                actions.child(
                                    div()
                                        .id("waiting")
                                        .debug_selector(|| "studio-notice-waiting".into())
                                        .role(Role::Status)
                                        .aria_label(label.clone())
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(label),
                                )
                            }),
                    )
                    .into_any_element()
            });
        self.mounted = Some(Projection {
            visible,
            waiting,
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

    fn draw_receipts(cx: &mut VisualTestContext) -> String {
        cx.run_until_parked();
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json().unwrap()
        })
    }

    fn advance_receipts(cx: &mut VisualTestContext, millis: u64) -> String {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(millis));
        cx.update(Window::simulate_next_frame);
        draw_receipts(cx)
    }

    #[gpui::test]
    fn top_right_receipt_has_a_readable_and_safe_animation_path(cx: &mut TestAppContext) {
        let _locale = locale::lock_component_locale_for_test();
        cx.update(|app| app.set_reduce_motion(false));
        let (notices, cx) = mount(cx).expect("mount real Kit receipts");
        let detail = "A synthetic long report that must remain available in full. ".repeat(30);
        for (width, height, language, size, reduced, dismiss_label) in [
            (640., 480., Language::Vi, 18, false, "Đóng"),
            (1440., 900., Language::En, 16, false, "Dismiss"),
            (640., 480., Language::Vi, 18, true, "Đóng"),
        ] {
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = language;
                style.size = size;
                style.reduce_motion = reduced;
                theme::update(app, style, window.appearance());
            });
            cx.simulate_resize(gpui::size(px(width), px(height)));
            let _ = draw_receipts(cx);
            assert_eq!(
                cx.update(|window, app| (window.rem_size(), app.reduce_motion())),
                (px(f32::from(size)), reduced)
            );
            update_notices(&notices, cx, |notices, window, cx| {
                notices.update(
                    &NoticeEvent::Show(
                        NoticeSource::Sync,
                        NoticeLevel::Warning,
                        detail.clone().into(),
                    ),
                    window,
                    cx,
                );
            });
            for elapsed in [0, 80, 200, 220] {
                let tree = advance_receipts(cx, elapsed);
                let card = cx.debug_bounds("studio-notice-sync").unwrap();
                let button = cx.debug_bounds("dismiss-studio-notice-sync").unwrap();
                let (viewport, rem, bottom) = cx.update(|window, app| {
                    (
                        window.fully_visible_bounds(),
                        window.rem_size(),
                        app.theme().notification.margins.bottom,
                    )
                });
                assert!((viewport.right() - card.right() - rem).abs() <= px(3.));
                assert!(
                    card.top() >= viewport.top() + rem * 6. - px(2.),
                    "{width}x{height} {reduced}: notification crossed the toolbar runway: {card:?}"
                );
                assert!(
                    card.bottom() <= viewport.bottom() - bottom + px(2.),
                    "{width}x{height}: notification overlaps bottom controls: {card:?}"
                );
                assert!(card.size.width >= rem * 23.);
                assert!(button.size.height >= rem * 1.5 && card.contains(&button.center()));
                assert!(tree.contains(&detail) && tree.contains(dismiss_label));
                if elapsed == 0 || elapsed == 220 {
                    eprintln!(
                        "{width}x{height} {language:?} reduced={reduced}, frame={elapsed}: card={card:?}, dismiss={button:?}"
                    );
                }
            }
            let scroll = notices.read_with(cx, |notices, _| {
                notices.test_message_scroll(NoticeSource::Sync).unwrap()
            });
            assert!(scroll.max_offset().y > px(0.));
            let button = cx.debug_bounds("dismiss-studio-notice-sync").unwrap();
            cx.simulate_click(button.center(), Modifiers::none());
            assert!(!advance_receipts(cx, 250).contains(&detail));
        }
    }

    #[gpui::test]
    fn pending_receipts_keep_their_own_priority_and_full_display_time(cx: &mut TestAppContext) {
        let _locale = locale::lock_component_locale_for_test();
        let (notices, cx) = mount(cx).expect("mount real Kit receipts");
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = Language::En;
            style.reduce_motion = true;
            theme::update(app, style, window.appearance());
        });
        update_notices(&notices, cx, |notices, window, cx| {
            notices.project(Workspace::Settings, false, window, cx);
            for (source, level, text) in [
                (
                    NoticeSource::Schedule,
                    NoticeLevel::Success,
                    "Synthetic first confirmation",
                ),
                (
                    NoticeSource::Watch,
                    NoticeLevel::Success,
                    "Synthetic second confirmation",
                ),
                (
                    NoticeSource::Sync,
                    NoticeLevel::Error,
                    "Synthetic urgent error",
                ),
            ] {
                notices.update(&NoticeEvent::Show(source, level, text.into()), window, cx);
            }
        });
        let tree = advance_receipts(cx, 6_000);
        assert!(tree.contains("Synthetic urgent error") && tree.contains("2 more notifications"));
        assert!(
            !tree.contains("Synthetic first confirmation")
                && !tree.contains("Synthetic second confirmation")
        );
        notices.read_with(cx, |notices, _| {
            assert_eq!(notices.active.len(), 3);
            assert_eq!(
                notices
                    .active
                    .iter()
                    .filter(|n| n.mounted.is_some())
                    .count(),
                1
            );
        });
        let button = cx.debug_bounds("dismiss-studio-notice-sync").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.simulate_mouse_move(point(px(0.), px(0.)), None, Modifiers::none());
        let tree = draw_receipts(cx);
        assert!(
            tree.contains("Synthetic first confirmation") && tree.contains("1 more notification")
        );
        let _ = advance_receipts(cx, 450);
        assert!(advance_receipts(cx, 4_500).contains("Synthetic first confirmation"));
        let _ = advance_receipts(cx, 600);
        let exiting = cx
            .debug_bounds("studio-notice-schedule")
            .expect("the reduced-motion exit is still mounted");
        eprintln!("Reduced-motion auto-hide exit: {exiting:?}");
        assert!(
            exiting.top()
                >= cx.update(|window, _| window.fully_visible_bounds().top()
                    + window.rem_size() * 6.
                    - px(2.))
        );
        let tree = advance_receipts(cx, 250);
        assert!(!tree.contains("Synthetic first confirmation"));
        assert!(tree.contains("Synthetic second confirmation"));
        let _ = advance_receipts(cx, 450);
        assert!(advance_receipts(cx, 4_500).contains("Synthetic second confirmation"));
        let _ = advance_receipts(cx, 600);
        assert!(!advance_receipts(cx, 250).contains("Synthetic second confirmation"));
        notices.read_with(cx, |notices, _| assert!(notices.active.is_empty()));
    }

    #[gpui::test]
    fn leaving_settings_consumes_only_the_displayed_receipt(cx: &mut TestAppContext) {
        let (notices, cx) = mount(cx).expect("mount real Kit receipts");
        update_notices(&notices, cx, |notices, window, cx| {
            notices.project(Workspace::Settings, false, window, cx);
            notices.update(
                &NoticeEvent::Show(
                    NoticeSource::Sync,
                    NoticeLevel::Error,
                    "Urgent synthetic result".into(),
                ),
                window,
                cx,
            );
            notices.update(
                &NoticeEvent::Show(
                    NoticeSource::Schedule,
                    NoticeLevel::Success,
                    "Queued synthetic result".into(),
                ),
                window,
                cx,
            );
            assert_eq!(notices.active.len(), 2);
            notices.project(Workspace::Dashboard, false, window, cx);
            assert_eq!(
                notices.active.len(),
                2,
                "undisplayed Settings result remains pending"
            );
            notices.project(Workspace::Settings, false, window, cx);
            assert_eq!(notices.active[1].mounted.as_ref().unwrap().waiting.get(), 1);
        });
        let tree = advance_receipts(cx, 450);
        assert!(!tree.contains("Queued synthetic result"));
        let button = cx.debug_bounds("dismiss-studio-notice-sync").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        assert!(draw_receipts(cx).contains("Queued synthetic result"));
        update_notices(&notices, cx, |notices, window, cx| {
            notices.project(Workspace::Dashboard, false, window, cx);
            assert!(
                notices.active.is_empty(),
                "the displayed Settings receipt is consumed"
            );
            notices.project(Workspace::Settings, false, window, cx);
        });
        assert!(!draw_receipts(cx).contains("Queued synthetic result"));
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
            assert!(notices.active[1].mounted.is_none());
            assert!(!previous.get(), "a displaced projection is redacted");
            assert_eq!(notices.active[0].mounted.as_ref().unwrap().waiting.get(), 1);
            notices.update(&NoticeEvent::Clear(NoticeSource::Sync), window, cx);
            assert_eq!(notices.active.len(), 1);
            let resumed = Rc::clone(&notices.active[0].mounted.as_ref().unwrap().visible);
            assert!(resumed.get() && !Rc::ptr_eq(&previous, &resumed));
            // Redaction is synchronous, before the next Kit render or its exit animation.
            notices.project(Workspace::Dashboard, false, window, cx);
            assert!(!resumed.get());
            assert_eq!(notices.active.len(), 1);
            notices.project(Workspace::Photos, false, window, cx);
            assert!(notices.active[0].mounted.as_ref().unwrap().visible.get());
            assert!(!resumed.get());
        });
    }
}
