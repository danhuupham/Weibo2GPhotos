//! Studio activity uses the same job snapshot as the toolbar.
use super::{StudioRoot, StudioRoute, Workspace, dashboard::render_activity, theme::card};
use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::types::AppStateDto;
use gpui::{ClipboardItem, Context, Role, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    scroll::ScrollableElement,
    skeleton::Skeleton,
    v_flex,
};

impl StudioRoot {
    pub(super) fn toggle_activity(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.pending_route.is_some() || self.launcher.is_some() {
            return;
        }
        self.activity_open = !self.activity_open;
        self.copied_activity = false;
        if self.activity_open {
            self.return_focus = window.focused(cx);
            self.focus.focus(window, cx);
            self.dashboard.update(cx, super::DashboardPane::refresh);
        } else {
            self.return_focus
                .take()
                .unwrap_or_else(|| self.focus.clone())
                .focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn activity_panel(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let app = self.dashboard.read(cx).app.as_ref();
        let mut panel = v_flex()
            .w_full()
            .max_w(px(860.))
            .mx_auto()
            .gap_3()
            .p_5()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_2xl().child(tr("Activity")))
                    .child(
                        Button::new("close-activity")
                            .outline()
                            .label(tr("Close"))
                            .on_click(
                                cx.listener(|root, _, window, cx| root.toggle_activity(window, cx)),
                            ),
                    ),
            );
        if let Some(app) = app {
            panel = panel.child(render_activity(app, false));
            let (sync, maintenance) = super::dashboard::active_jobs(app);
            if sync.is_none() && maintenance.is_none() {
                panel = panel.child(tr("No active jobs"));
            }
            for job in [sync, maintenance].into_iter().flatten() {
                let progress = &job.progress;
                panel = panel.child(
                    card()
                        .child(tr(job.kind.display_label()))
                        .children(progress.album.clone())
                        .child(message(
                            "Rejected {} · Failed {}",
                            &[&progress.photos_rejected, &progress.photos_failed],
                        )),
                );
            }
            if !app.auth.gp_auth_ok {
                panel = panel.child(tr("Check your Google Photos connection before uploading."));
            }
            let links = [
                (
                    tr("Sync history"),
                    StudioRoute::Workspace(Workspace::Issues),
                ),
                (
                    tr("Failed photos"),
                    StudioRoute::PhotosStatus("failed".into()),
                ),
                (
                    tr("Open trash"),
                    StudioRoute::PhotosStatus("trashed".into()),
                ),
                (tr("Connections"), StudioRoute::Connections),
            ]
            .into_iter()
            .map(|(label, route)| {
                Button::new(label)
                    .outline()
                    .label(label)
                    .on_click(cx.listener(move |root, _, window, cx| {
                        root.toggle_activity(window, cx);
                        root.navigate(route.clone(), window, cx);
                    }))
            });
            let copy = Button::new("copy-diagnostics")
                .primary()
                .debug_selector(|| "copy-diagnostics".into())
                .label(if self.copied_activity {
                    tr("Copied")
                } else {
                    tr("Copy diagnostics")
                })
                .on_click(cx.listener(|root, _, _, cx| {
                    if let Some(state) = &root.dashboard.read(cx).app {
                        cx.write_to_clipboard(ClipboardItem::new_string(diagnostics(state)));
                        root.copied_activity = true;
                        cx.notify();
                    }
                }));
            let refresh = Button::new("retry-status")
                .outline()
                .label(tr("Refresh status"))
                .on_click(cx.listener(|root, _, _, cx| {
                    root.copied_activity = false;
                    root.dashboard.update(cx, super::DashboardPane::reload);
                }));
            let disclosure = tr(
                "Includes version, connection states, job phase and counts. Excludes names, paths, IDs and raw errors.",
            );
            panel = panel
                .child(h_flex().gap_2().flex_wrap().children(links))
                .child(
                    card()
                        .child(tr("Diagnostics"))
                        .child(disclosure)
                        .child(h_flex().gap_2().flex_wrap().child(copy).child(refresh)),
                );
        } else {
            panel = panel.child(activity_status_placeholder(cx.theme().skeleton));
        }
        div()
            .id("studio-activity")
            .role(Role::Dialog)
            .aria_label(tr("Activity"))
            .size_full()
            .child(panel)
            .overflow_y_scrollbar()
    }
}

// A single Kit pulse leaves the rest of the initial Activity card static.
fn activity_status_placeholder(fill: gpui::Hsla) -> gpui::Stateful<gpui::Div> {
    card()
        .id("activity-status-loading")
        .debug_selector(|| "activity-status-loading".to_owned())
        .role(Role::Status)
        .aria_label(tr("Checking Studio status…"))
        .child(Skeleton::new().w(px(152.)).max_w_full().h_3().rounded_md())
        .children(
            [0.66, 0.42]
                .into_iter()
                .map(|width| div().w(gpui::relative(width)).h_3().rounded_md().bg(fill)),
        )
}

// Use only typed fields. Provider errors and progress messages can contain private data.
pub(super) fn diagnostics(app: &AppStateDto) -> String {
    let mut lines = vec![format!(
        "Studio {} · {}\nWeibo {:?} · Google Photos {:?}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        app.auth.weibo_status,
        app.auth.gp_auth_status
    )];
    let (sync, maintenance) = super::dashboard::active_jobs(app);
    for job in [sync, maintenance].into_iter().flatten() {
        let p = &job.progress;
        lines.push(format!(
            "{} · {} · preview={} · stopping={} · rejected={} · failed={}",
            job.kind.display_label(),
            p.phase,
            job.dry_run,
            job.stop_requested,
            p.photos_rejected,
            p.photos_failed
        ));
    }
    if let Some(last) = &app.last_outcome {
        lines.push(format!(
            "Last {} · job-level error={} (individual photo results excluded) · interrupted={}",
            last.kind.display_label(),
            last.is_failure(),
            last.interrupted
        ));
    }
    lines.join("\n")
}
