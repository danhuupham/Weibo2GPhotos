//! Studio activity uses the same job snapshot as the toolbar.

use std::time::Duration;

use gpui::{
    App, Context, Div, Render, Role, Subscription, WeakEntity, Window, div, point, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Icon, IconName, WindowExt, button::Button, h_flex, skeleton::Skeleton, v_flex,
};
use w2g_studio_core::{
    diagnostics::{DIAGNOSTICS_DISCLOSURE, copy_diagnostics_button, diagnostics_clipboard},
    input::content_viewport,
    locale::tr,
    motion::{self, HoverIcon, HoverIconExt as _},
    route::{SettingsSection as Section, StudioRoute, Workspace},
    theme,
};
use w2g_studio_monitor::dashboard::{DashboardPane, render_activity};

use crate::root::{ReturnFocus, StudioRoot};

/// The full Lucide catalog is not part of Kit's default asset bundle.
pub(crate) fn activity_icon() -> Icon {
    crate::icons::embedded_icon(gpui_kit_assets::IconName::Activity)
        .unwrap_or_else(|| Icon::new(IconName::Bell))
}

// The overlay is a retained view. Observe the Studio owner because dashboard
// snapshots and copy receipts can change while the sheet is already open.
struct ActivityView {
    owner: WeakEntity<StudioRoot>,
    footer: bool,
    _subscription: Subscription,
}

impl Render for ActivityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _locale = theme::paint_scope(cx);
        self.owner
            .update(cx, |root, cx| {
                if self.footer {
                    root.activity_section(2, root.activity_diagnostics(cx), window, cx)
                        .into_any_element()
                } else {
                    root.activity_panel(window, cx).into_any_element()
                }
            })
            .unwrap_or_else(|_| gpui::Empty.into_any_element())
    }
}

impl StudioRoot {
    pub(crate) fn toggle_activity(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.activity_open {
            self.close_activity(window, cx);
            return;
        }
        let previous = self.capture_return_focus(window, cx);
        self.open_activity(previous, window, cx);
    }

    pub(crate) fn open_activity(
        &mut self,
        previous: Option<ReturnFocus>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.activity_open
            || self.discard_dialog.is_some()
            || self.launcher.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
        {
            return;
        }
        self.return_focus = previous;
        self.invalidate_workspace_actions(cx);
        self.activity_open = true;
        self.activity_open_epoch = self.activity_open_epoch.wrapping_add(1);
        self.copied_activity = false;
        let owner = cx.entity();
        let view = cx.new(|cx| ActivityView {
            owner: owner.downgrade(),
            footer: false,
            _subscription: cx.observe(&owner, |_, _, cx| cx.notify()),
        });
        let footer = cx.new(|cx| ActivityView {
            owner: owner.downgrade(),
            footer: true,
            _subscription: cx.observe(&owner, |_, _, cx| cx.notify()),
        });
        let owner = owner.downgrade();
        let initial_focus = std::cell::Cell::new(true);
        let focus = self.activity_panel_focus.clone();
        window.open_sheet(cx, move |sheet, window, cx| {
            let _locale = theme::paint_scope(cx);
            if initial_focus.replace(false) {
                focus.focus(window, cx);
            }
            let owner = owner.clone();
            sheet
                .title(tr("Activity"))
                .size((window.rem_size() * 32.).min(content_viewport(window).width * 0.92))
                .overlay_closable(true)
                .on_close(move |_, window, cx| {
                    // Kit has already closed the sheet when this callback runs.
                    let _ = owner.update(cx, |root, cx| root.finish_activity(window, cx));
                })
                .child(view.clone())
                .footer(footer.clone())
        });
        self.project_notices(window, cx);
        self.dashboard.update(cx, DashboardPane::refresh);
        cx.notify();
    }

    #[doc(hidden)]
    pub fn close_activity(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.activity_open {
            window.close_sheet(cx);
            self.finish_activity(window, cx);
        }
    }

    fn finish_activity(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.activity_open {
            return;
        }
        self.activity_open = false;
        self.copied_activity = false;
        self.invalidate_workspace_actions(cx);
        let previous_focus = self.return_focus.take();
        self.restore_return_focus(previous_focus, window, cx);
        cx.notify();
    }

    fn activity_section(
        &self,
        ix: usize,
        section: Div,
        window: &mut Window,
        cx: &mut App,
    ) -> motion::MotionOffset {
        let sample = motion::stagger_enter(
            format!("activity-section-{}-{ix}", self.activity_open_epoch),
            ix,
            8,
            Duration::from_millis(24),
            point(Default::default(), window.rem_size() * 0.25),
            motion::enter_transition(cx),
            window,
            cx,
        );
        motion::MotionOffset::new(section.opacity(sample.opacity), sample.offset)
    }

    fn activity_panel(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let app = self.dashboard.read(cx).app.as_ref();
        let mut panel = v_flex().w_full().gap_3().py_2();
        if let Some(app) = app {
            let summary = render_activity(app, cx);
            let links = [
                (
                    "History",
                    Some(HoverIcon::from(IconName::FileText)),
                    StudioRoute::Workspace(Workspace::History),
                ),
                (
                    "Failed photos",
                    Some(HoverIcon::from(IconName::CircleAlert)),
                    StudioRoute::PhotosStatus("failed".into()),
                ),
                (
                    "Open trash",
                    crate::icons::embedded_icon(gpui_kit_assets::IconName::Trash)
                        .map(|icon| HoverIcon::tilt(icon, -8.)),
                    StudioRoute::PhotosStatus("trashed".into()),
                ),
                (
                    Section::Connections.label_key(),
                    Some(HoverIcon::from(IconName::Network)),
                    StudioRoute::Settings(Section::Connections),
                ),
            ]
            .into_iter()
            .map(|(label, icon, route)| Self::activity_route_button(label, icon, route, cx));
            let actions = v_flex()
                .gap_2()
                .rounded_lg()
                .bg(theme::card_surface(cx))
                .border_1()
                .border_color(cx.theme().border)
                .p_3()
                .child(theme::eyebrow(tr("Quick actions"), cx))
                .when(!app.auth.gp_auth_ok, |actions| {
                    actions.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().warning)
                            .child(tr("Check your Google Photos connection before uploading.")),
                    )
                })
                .child(h_flex().gap_2().flex_wrap().children(links));
            panel = panel
                .child(self.activity_section(0, summary, window, cx))
                .child(self.activity_section(1, actions, window, cx));
        } else {
            panel = panel.child(activity_status_placeholder(cx.theme().skeleton));
        }
        // The native Sheet scrolls this intrinsic-height content. A nested
        // full-height scroll view would push its footer beyond the client.
        div()
            .id("studio-activity-scroll")
            .debug_selector(|| "studio-activity-scroll".into())
            .track_focus(&self.activity_panel_focus)
            .w_full()
            .min_w_0()
            .flex_none()
            .child(panel)
    }

    pub(crate) fn activity_route_button(
        key: &'static str,
        icon: Option<HoverIcon>,
        route: StudioRoute,
        cx: &Context<'_, Self>,
    ) -> gpui::AnyElement {
        let label = tr(key);
        Button::new(key)
            .label(label)
            .debug_selector(move || format!("activity-route-{label}"))
            .on_click(cx.listener(move |root, _, window, cx| {
                let previous = root.return_focus.clone();
                root.close_activity(window, cx);
                root.navigate_from(route.clone(), previous, window, cx);
            }))
            .map(|button| match icon {
                Some(icon) => button.hover_icon(icon),
                None => button.into_any_element(),
            })
    }

    fn activity_diagnostics(&self, cx: &Context<'_, Self>) -> Div {
        if self.dashboard.read(cx).app.is_none() {
            return div();
        }
        let copy = copy_diagnostics_button("copy-diagnostics")
            .track_focus(&self.activity_copy_focus)
            .on_click(cx.listener(|root, _, _, cx| {
                if let Some(state) = &root.dashboard.read(cx).app {
                    cx.write_to_clipboard(diagnostics_clipboard(state));
                    root.copied_activity = true;
                    cx.notify();
                }
            }))
            .hover_icon(IconName::Copy);
        let refresh = Button::new("retry-status")
            .debug_selector(|| "retry-activity-status".into())
            .label(tr("Refresh status"))
            .on_click(cx.listener(|root, _, _, cx| {
                root.copied_activity = false;
                root.dashboard.update(cx, DashboardPane::reload);
                cx.notify();
            }))
            .hover_icon(IconName::RefreshCw);
        v_flex()
            .w_full()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_3()
            .child(h_flex().gap_2().flex_wrap().child(copy).child(refresh))
            .child(
                v_flex()
                    .debug_selector(|| "activity-notice-lane".into())
                    .min_h_10()
                    .justify_center()
                    .when_else(
                        self.copied_activity,
                        |lane| lane.child(self.activity_copy_notice(cx)),
                        |lane| {
                            lane.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(DIAGNOSTICS_DISCLOSURE)),
                            )
                        },
                    ),
            )
    }

    fn activity_copy_notice(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        h_flex()
            .id("activity-copy-notice")
            .debug_selector(|| "activity-copy-notice".into())
            .gap_2()
            .child(
                Icon::new(IconName::CircleCheck)
                    .size_4()
                    .text_color(cx.theme().success),
            )
            .child(
                div()
                    .id("activity-copy-status")
                    .role(Role::Status)
                    .aria_label(tr("Diagnostics copied."))
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(tr("Diagnostics copied.")),
            )
            .child(
                Button::new("dismiss-activity-copy")
                    .track_focus(&self.activity_notice_focus)
                    .label(tr("Dismiss"))
                    .debug_selector(|| "dismiss-activity-copy".into())
                    .on_click(cx.listener(|root, _, window, cx| {
                        if root.activity_notice_focus.is_focused(window) {
                            root.activity_copy_focus.focus(window, cx);
                        }
                        root.copied_activity = false;
                        cx.notify();
                    })),
            )
    }
}

// Only the first line pulses while Activity loads.
fn activity_status_placeholder(fill: gpui::Hsla) -> gpui::Stateful<Div> {
    v_flex()
        .id("activity-status-loading")
        .debug_selector(|| "activity-status-loading".to_owned())
        .role(Role::Status)
        .aria_label(tr("Checking Studio status…"))
        .gap_3()
        .child(Skeleton::new().w(px(152.)).max_w_full().h_3().rounded_md())
        .children(
            [0.66, 0.42]
                .into_iter()
                .map(|width| div().w(gpui::relative(width)).h_3().rounded_md().bg(fill)),
        )
}
