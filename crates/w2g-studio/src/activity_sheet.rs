//! Studio activity uses the same job snapshot as the toolbar.

use gpui::{Context, Div, Render, Role, Subscription, WeakEntity, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Icon, IconName, WindowExt,
    button::{Button, ButtonVariants},
    group_box::{GroupBox, GroupBoxVariants},
    h_flex,
    skeleton::Skeleton,
    v_flex,
};
use w2g_studio_core::{
    diagnostics::{DIAGNOSTICS_DISCLOSURE, diagnostics_clipboard},
    input::content_viewport,
    locale::tr,
    route::{SettingsSection as Section, StudioRoute, Workspace},
    theme,
};
use w2g_studio_monitor::dashboard::{DashboardPane, EXTERNAL_LIBRARY_LOCK_REASON, render_activity};

use crate::root::{ReturnFocus, StudioRoot};

// The overlay is a retained view. Observe the Studio owner because dashboard
// snapshots and copy receipts can change while the sheet is already open.
struct ActivityView {
    owner: WeakEntity<StudioRoot>,
    footer: bool,
    _subscription: Subscription,
}

impl Render for ActivityView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _locale = theme::paint_scope(cx);
        self.owner
            .update(cx, |root, cx| {
                if self.footer {
                    root.activity_copy_notice(cx).into_any_element()
                } else {
                    root.activity_panel(cx).into_any_element()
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
                .size(px(860.).min(content_viewport(window).width * 0.92))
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

    pub(crate) fn activity_panel(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let app = self.dashboard.read(cx).app.as_ref();
        let mut panel = v_flex()
            .w_full()
            .max_w(px(860.))
            .mx_auto()
            .gap_4()
            .px_1()
            .py_2();
        if let Some(app) = app {
            panel = panel.child(render_activity(app, false, cx));
            let locked = app.external_lock_holder.is_some();
            let job_status = if locked {
                Some(tr(EXTERNAL_LIBRARY_LOCK_REASON))
            } else if app.activity_jobs().next().is_none() {
                Some(tr("No active jobs"))
            } else {
                None
            };
            let warning_color = cx.theme().warning;
            let muted_color = cx.theme().muted_foreground;
            panel = panel.child(
                div()
                    .id("activity-job-status")
                    .debug_selector(|| "activity-job-status".into())
                    .h_5()
                    .flex_none()
                    .text_sm()
                    .text_color(muted_color)
                    .when_some(job_status, |status, label| {
                        status
                            .role(Role::Status)
                            .aria_label(label)
                            .child(label)
                            .when(locked, |status| status.text_color(warning_color))
                    }),
            );
            if !app.auth.gp_auth_ok {
                panel = panel.child(
                    div()
                        .text_sm()
                        .text_color(warning_color)
                        .child(tr("Check your Google Photos connection before uploading.")),
                );
            }
            let links = [
                (
                    tr("History"),
                    IconName::FileText,
                    StudioRoute::Workspace(Workspace::History),
                ),
                (
                    tr("Failed photos"),
                    IconName::CircleAlert,
                    StudioRoute::PhotosStatus("failed".into()),
                ),
                (
                    tr("Open trash"),
                    IconName::Delete,
                    StudioRoute::PhotosStatus("trashed".into()),
                ),
                (
                    Section::Connections.label(),
                    IconName::Network,
                    StudioRoute::Settings(Section::Connections),
                ),
            ]
            .into_iter()
            .map(|(label, icon, route)| Self::activity_route_button(label, icon, route, cx));
            panel = panel
                .child(
                    v_flex()
                        .gap_2()
                        .child(theme::eyebrow(tr("Quick actions"), cx))
                        .child(h_flex().gap_2().flex_wrap().children(links)),
                )
                .child(self.activity_diagnostics(cx));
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
        label: &'static str,
        icon: IconName,
        route: StudioRoute,
        cx: &Context<'_, Self>,
    ) -> Button {
        Button::new(label)
            .outline()
            .icon(icon)
            .label(label)
            .debug_selector(move || format!("activity-route-{label}"))
            .on_click(cx.listener(move |root, _, window, cx| {
                let previous = root.return_focus.clone();
                root.close_activity(window, cx);
                root.navigate_from(route.clone(), previous, window, cx);
            }))
    }

    fn activity_diagnostics(&self, cx: &Context<'_, Self>) -> GroupBox {
        let copy = Button::new("copy-diagnostics")
            .outline()
            .icon(IconName::Copy)
            .track_focus(&self.activity_copy_focus)
            .debug_selector(|| "copy-diagnostics".into())
            .label(tr("Copy diagnostics"))
            .on_click(cx.listener(|root, _, _, cx| {
                if let Some(state) = &root.dashboard.read(cx).app {
                    cx.write_to_clipboard(diagnostics_clipboard(state));
                    root.copied_activity = true;
                    cx.notify();
                }
            }));
        let refresh = Button::new("retry-status")
            .ghost()
            .icon(IconName::RefreshCw)
            .debug_selector(|| "retry-activity-status".into())
            .label(tr("Refresh status"))
            .on_click(cx.listener(|root, _, _, cx| {
                root.copied_activity = false;
                root.dashboard.update(cx, DashboardPane::reload);
                cx.notify();
            }));
        GroupBox::new()
            .id("activity-diagnostics")
            .outline()
            .title(tr("Diagnostics"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(DIAGNOSTICS_DISCLOSURE)),
            )
            .child(h_flex().gap_2().flex_wrap().child(copy).child(refresh))
    }

    fn activity_copy_notice(&self, cx: &Context<'_, Self>) -> Div {
        // Reserve a footer at the active text scale. The notice uses a two-rem
        // button, rem-based padding/insets, and room for a wrapped translation.
        // The footer stays the same size whether or not the notice is present.
        div()
            .debug_selector(|| "activity-notice-lane".into())
            .relative()
            .flex_none()
            .h(gpui::rems(4.5))
            .w_full()
            .max_w(px(860.))
            .mx_auto()
            .when(self.copied_activity, |lane| {
                lane.child(
                    div()
                        .id("activity-copy-notice")
                        .debug_selector(|| "activity-copy-notice".into())
                        .absolute()
                        .bottom_2()
                        .right_5()
                        .max_w(gpui::relative(0.9))
                        .occlude()
                        .child(
                            GroupBox::new()
                                .id("activity-copy-group")
                                .fill()
                                .content_style(gpui::StyleRefinement::default().p_2())
                                .child(
                                    h_flex()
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
                                                .min_w_0()
                                                .whitespace_normal()
                                                .child(tr("Diagnostics copied.")),
                                        )
                                        .child(
                                            Button::new("dismiss-activity-copy")
                                                .ghost()
                                                .track_focus(&self.activity_notice_focus)
                                                .label(tr("Dismiss"))
                                                .debug_selector(|| "dismiss-activity-copy".into())
                                                .on_click(cx.listener(|root, _, window, cx| {
                                                    if root.activity_notice_focus.is_focused(window)
                                                    {
                                                        root.activity_copy_focus.focus(window, cx);
                                                    }
                                                    root.copied_activity = false;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        ),
                )
            })
    }
}

// A single Kit pulse leaves the rest of the initial Activity card static.
fn activity_status_placeholder(fill: gpui::Hsla) -> gpui::Stateful<Div> {
    div()
        .id("activity-status-loading")
        .debug_selector(|| "activity-status-loading".to_owned())
        .role(Role::Status)
        .aria_label(tr("Checking Studio status…"))
        .child(
            GroupBox::new()
                .id("activity-loading-group")
                .outline()
                .child(Skeleton::new().w(px(152.)).max_w_full().h_3().rounded_md())
                .children(
                    [0.66, 0.42]
                        .into_iter()
                        .map(|width| div().w(gpui::relative(width)).h_3().rounded_md().bg(fill)),
                ),
        )
}
