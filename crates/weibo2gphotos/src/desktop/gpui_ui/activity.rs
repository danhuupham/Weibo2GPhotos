//! Studio activity uses the same job snapshot as the toolbar.
use super::{
    StudioRoot, StudioRoute, Workspace,
    dashboard::{EXTERNAL_LIBRARY_LOCK_REASON, render_activity},
    theme::{FontRole, Tone, card, tone, with_role_font},
};
use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::types::AppStateDto;
use gpui::{ClipboardItem, Context, Div, Role, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Icon, IconName,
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
        let mut panel = with_role_font(v_flex(), FontRole::Data)
            .w_full()
            .max_w(px(860.))
            .mx_auto()
            .gap_3()
            .p_5()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        with_role_font(div(), FontRole::Headings)
                            .text_2xl()
                            .child(tr("Activity")),
                    )
                    .child(
                        with_role_font(Button::new("close-activity"), FontRole::Navigation)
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
            let locked = app.external_lock_holder.is_some();
            let job_status = if locked {
                Some(tr(EXTERNAL_LIBRARY_LOCK_REASON))
            } else if sync.is_none() && maintenance.is_none() {
                Some(tr("No active jobs"))
            } else {
                None
            };
            panel = panel.child(
                div()
                    .id("activity-job-status")
                    .debug_selector(|| "activity-job-status".into())
                    .h_5()
                    .flex_none()
                    .when_some(job_status, |status, label| {
                        status
                            .role(Role::Status)
                            .aria_label(label)
                            .child(label)
                            .when(locked, |status| status.text_color(tone(Tone::Warning)))
                    }),
            );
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
            .map(|(label, route)| Self::activity_route_button(label, route, cx));
            panel = panel
                .child(h_flex().gap_2().flex_wrap().children(links))
                .child(self.activity_diagnostics(cx));
        } else {
            panel = panel.child(activity_status_placeholder(cx.theme().skeleton));
        }
        div()
            .id("studio-activity")
            .role(Role::Dialog)
            .aria_label(tr("Activity"))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("studio-activity-scroll")
                    .debug_selector(|| "studio-activity-scroll".into())
                    .flex_1()
                    .min_h_0()
                    .child(panel)
                    .overflow_y_scrollbar(),
            )
            .child(self.activity_copy_notice(cx))
    }

    pub(super) fn activity_route_button(
        label: &'static str,
        route: StudioRoute,
        cx: &Context<'_, Self>,
    ) -> Button {
        with_role_font(Button::new(label), FontRole::Navigation)
            .outline()
            .label(label)
            .debug_selector(move || format!("activity-route-{label}"))
            .on_click(cx.listener(move |root, _, window, cx| {
                root.toggle_activity(window, cx);
                root.navigate(route.clone(), window, cx);
            }))
    }

    fn activity_diagnostics(&self, cx: &Context<'_, Self>) -> Div {
        let copy = Button::new("copy-diagnostics")
            .primary()
            .track_focus(&self.activity_copy_focus)
            .debug_selector(|| "copy-diagnostics".into())
            .label(tr("Copy diagnostics"))
            .on_click(cx.listener(|root, _, _, cx| {
                if let Some(state) = &root.dashboard.read(cx).app {
                    cx.write_to_clipboard(ClipboardItem::new_string(diagnostics(state)));
                    root.copied_activity = true;
                    cx.notify();
                }
            }));
        let refresh = Button::new("retry-status")
            .outline()
            .debug_selector(|| "retry-activity-status".into())
            .label(tr("Refresh status"))
            .on_click(cx.listener(|root, _, _, cx| {
                root.copied_activity = false;
                root.dashboard.update(cx, super::DashboardPane::reload);
                cx.notify();
            }));
        let disclosure = tr(
            "Includes version, connection states, job phase and counts. Excludes names, paths, IDs and raw errors.",
        );
        card()
            .child(tr("Diagnostics"))
            .child(disclosure)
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
                    card()
                        .id("activity-copy-notice")
                        .debug_selector(|| "activity-copy-notice".into())
                        .absolute()
                        .bottom_2()
                        .right_5()
                        .max_w(gpui::relative(0.9))
                        .p_2()
                        .shadow_md()
                        .occlude()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::CircleCheck)
                                        .size_4()
                                        .text_color(tone(Tone::Success)),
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
                                            if root.activity_notice_focus.is_focused(window) {
                                                root.activity_copy_focus.focus(window, cx);
                                            }
                                            root.copied_activity = false;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
    }
}

// A single Kit pulse leaves the rest of the initial Activity card static.
fn activity_status_placeholder(fill: gpui::Hsla) -> gpui::Stateful<Div> {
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

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod gpui_tests {
    use super::*;
    use crate::desktop::{
        gpui_ui::{
            locale::Language,
            notices::{NoticeEvent, NoticeLevel, NoticeSource},
            preferences::Style,
            theme,
        },
        runtime::DesktopRuntime,
        types::{AuthStatusDto, LiveWatchStatusDto, ScheduleDto},
    };
    use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, point, size};
    use std::sync::Arc;
    use w2g_core::credentials::MemoryCredentialStore;

    const GLOBAL: &str = "Synthetic global Sync status";
    const PRIVATE: &str = "Synthetic private diagnostic path";

    #[gpui::test]
    fn copy_diagnostics_floats_without_shifting_activity_or_leaking_to_other_routes(
        cx: &mut TestAppContext,
    ) {
        assert!(
            check_activity_copy_notice(cx).is_some(),
            "Activity and its real copy and dismiss controls must mount"
        );
    }

    fn check_activity_copy_notice(cx: &mut TestAppContext) -> Option<()> {
        let temp = tempfile::tempdir().ok()?;
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            temp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.simulate_accessibility_activation();
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = Language::Vi;
            style.size = 18;
            style.reduce_motion = true;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root))?;
        let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
        dashboard.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(
                NoticeSource::Sync,
                NoticeLevel::Success,
                GLOBAL.into(),
            ));
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("studio-notice-sync").is_some());

        cx.simulate_keystrokes("ctrl-j");
        cx.run_until_parked();
        dashboard.update(cx, |dashboard, cx| {
            dashboard.app = Some(diagnostics_fixture());
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("studio-notice-sync").is_none());
        assert!(cx.debug_bounds("activity-copy-notice").is_none());
        let geometry = scrolled_activity_geometry(cx)?;
        exercise_copy_and_dismiss(cx, &studio, geometry)?;

        assert!(cx.debug_bounds("activity-copy-notice").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("activity-copy-notice").is_none());
        assert!(cx.debug_bounds("studio-notice-sync").is_some());
        cx.simulate_keystrokes("ctrl-j");
        cx.run_until_parked();
        assert!(cx.debug_bounds("activity-copy-notice").is_none());
        Some(())
    }

    fn exercise_copy_and_dismiss(
        cx: &mut VisualTestContext,
        studio: &Entity<StudioRoot>,
        geometry: ActivityGeometry,
    ) -> Option<()> {
        let before = diagnostics_bounds(cx)?;
        assert!(before.iter().all(|bounds| {
            bounds.top() >= geometry.viewport.top() && bounds.bottom() <= geometry.viewport.bottom()
        }));
        click_activity(cx, "copy-diagnostics")?;
        assert_activity_notice_layout(cx, geometry)?;
        assert_eq!(diagnostics_bounds(cx)?, before);
        let clipboard =
            cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))?;
        assert_eq!(clipboard, diagnostics(&diagnostics_fixture()));
        assert!(
            clipboard.contains("Studio "),
            "public version stays in the report"
        );
        assert!(
            !clipboard.contains(PRIVATE),
            "private fields never reach the clipboard"
        );
        let tree = activity_tree(cx)?;
        assert!(tree.contains("Đã sao chép chẩn đoán."));
        assert!(!tree.contains(PRIVATE));
        assert!(!tree.contains(GLOBAL));
        click_activity(cx, "dismiss-activity-copy")?;
        assert!(cx.debug_bounds("activity-copy-notice").is_none());
        assert_eq!(activity_geometry(cx)?, geometry);
        assert_eq!(diagnostics_bounds(cx)?, before);

        exercise_keyboard_copy_and_dismiss(cx, studio, before, geometry)
    }

    fn assert_activity_notice_layout(
        cx: &mut VisualTestContext,
        geometry: ActivityGeometry,
    ) -> Option<()> {
        let notice = cx.debug_bounds("activity-copy-notice")?;
        assert_eq!(activity_geometry(cx)?, geometry);
        let ActivityGeometry { viewport, lane, .. } = geometry;
        assert!(
            notice.left() >= lane.left()
                && notice.right() <= lane.right()
                && notice.top() >= lane.top()
                && notice.bottom() <= lane.bottom(),
            "18px Vietnamese notice {notice:?} must fit in the reserved footer {lane:?}"
        );
        assert!(
            notice.top() >= viewport.bottom(),
            "notice {notice:?} must not occlude the scroll viewport {viewport:?}"
        );
        let dismiss_button = cx.debug_bounds("dismiss-activity-copy")?;
        assert!(
            notice.contains(&dismiss_button.center()),
            "Dismiss button {dismiss_button:?} must be reachable inside notice {notice:?}"
        );
        Some(())
    }

    fn exercise_keyboard_copy_and_dismiss(
        cx: &mut VisualTestContext,
        studio: &Entity<StudioRoot>,
        before: [Bounds<Pixels>; 2],
        geometry: ActivityGeometry,
    ) -> Option<()> {
        let (copy, dismiss) = studio.read_with(cx, |studio, _| {
            (
                studio.activity_copy_focus.clone(),
                studio.activity_notice_focus.clone(),
            )
        });
        cx.update(|window, app| copy.focus(window, app));
        cx.run_until_parked();
        let enter = gpui::Keystroke::parse("enter").ok()?;
        press_enter(cx, &enter);
        assert_eq!(diagnostics_bounds(cx)?, before);
        assert_activity_notice_layout(cx, geometry)?;
        cx.simulate_keystrokes("tab tab");
        cx.run_until_parked();
        cx.update(|window, _| assert!(dismiss.is_focused(window)));
        press_enter(cx, &enter);
        cx.update(|window, _| assert!(copy.is_focused(window)));
        assert!(cx.debug_bounds("activity-copy-notice").is_none());
        assert_eq!(activity_geometry(cx)?, geometry);
        assert_eq!(diagnostics_bounds(cx)?, before);
        press_enter(cx, &enter);
        assert_activity_notice_layout(cx, geometry)
    }

    fn diagnostics_fixture() -> AppStateDto {
        AppStateDto {
            active_job: None,
            maintenance_job: None,
            last_outcome: None,
            external_lock_holder: None,
            db_exists: false,
            db_path: PRIVATE.into(),
            config_path: PRIVATE.into(),
            config_error: Some(PRIVATE.into()),
            auth: AuthStatusDto {
                gp_auth_detail: PRIVATE.into(),
                ..AuthStatusDto::default()
            },
            schedule: ScheduleDto::default(),
            live_watch: LiveWatchStatusDto::default(),
            album_count: 0,
            rev: 0,
            db_version: String::new(),
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct ActivityGeometry {
        viewport: Bounds<Pixels>,
        content: Bounds<Pixels>,
        lane: Bounds<Pixels>,
    }

    fn activity_geometry(cx: &mut VisualTestContext) -> Option<ActivityGeometry> {
        // In the Activity-only frame, Kit's single scrollbar overlay fills the
        // clipped area. The caller's selector instead tracks its scrolling content.
        Some(ActivityGeometry {
            viewport: cx.debug_bounds("scrollbar-overlay")?,
            content: cx.debug_bounds("studio-activity-scroll")?,
            lane: cx.debug_bounds("activity-notice-lane")?,
        })
    }

    fn scrolled_activity_geometry(cx: &mut VisualTestContext) -> Option<ActivityGeometry> {
        let before = activity_geometry(cx)?;
        assert_eq!(before.viewport.bottom(), before.lane.top());
        assert!(
            before.content.bottom() > before.viewport.bottom(),
            "fixture overflows"
        );
        scroll_activity(cx, before.viewport);

        let after = activity_geometry(cx)?;
        assert_eq!(after.viewport, before.viewport);
        assert_eq!(after.lane, before.lane);
        assert_eq!(after.content.size, before.content.size);
        assert!(
            after.content.top() < before.content.top(),
            "the real wheel must move the Activity content, not the viewport"
        );
        Some(after)
    }

    fn scroll_activity(cx: &mut VisualTestContext, viewport: Bounds<Pixels>) {
        let position = viewport.center();
        cx.simulate_mouse_move(position, None, Modifiers::none());
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-560.))),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }

    fn diagnostics_bounds(cx: &mut VisualTestContext) -> Option<[Bounds<Pixels>; 2]> {
        Some([
            cx.debug_bounds("copy-diagnostics")?,
            cx.debug_bounds("retry-activity-status")?,
        ])
    }

    fn click_activity(cx: &mut VisualTestContext, id: &'static str) -> Option<()> {
        let position = cx.debug_bounds(id)?.center();
        cx.simulate_click(position, Modifiers::none());
        cx.run_until_parked();
        Some(())
    }

    fn press_enter(cx: &mut VisualTestContext, enter: &gpui::Keystroke) {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: enter.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: enter.clone(),
        });
        cx.run_until_parked();
    }

    fn activity_tree(cx: &mut VisualTestContext) -> Option<String> {
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
    }
}
