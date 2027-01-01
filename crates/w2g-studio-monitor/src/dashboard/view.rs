use super::metrics::{photo_status, storage_size, summary_strip};
use super::{CHART_PLOT_HEIGHT, DashboardPane};
use crate::activity::{active_job_row, last_job_row};
use crate::entrance::Banner;
use gpui::prelude::*;
use gpui::{
    App, Context, Div, Entity, IntoElement, ParentElement, Render, Role, SharedString, Stateful,
    Styled, Window, div, point, px,
};
use gpui_component::alert::Alert;
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_component::group_box::GroupBox;
use gpui_component::scroll::ScrollableElement;
use gpui_component::status_bar::StatusBar;
use gpui_component::{ActiveTheme, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use std::time::Duration;
use w2g_core::datetime::format_local_schedule_stamp;
use w2g_desktop::types::{AppStateDto, ConnectionStatus};
use w2g_desktop::updates::CURRENT_VERSION;
use w2g_studio_core::icons;
use w2g_studio_core::input::{content_viewport, number};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, HoverIcon, HoverIconExt as _, MotionOffset};
use w2g_studio_core::route::{SettingsSection as Section, StudioRoute, Workspace};
use w2g_studio_core::theme::{
    card_hover_surface, eyebrow, muted_on_tint, numeric_font_in, paint_scope, section_title,
};

impl DashboardPane {
    pub fn status_bar(
        &self,
        width: gpui::Pixels,
        blocked: bool,
        window: &mut Window,
        on_open_accounts: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> StatusBar {
        // Budget the bar after the rail, allowing for long localized statuses at larger zoom.
        let rem = cx.theme().font_size;
        let tiny = width < rem * 48.;
        let version = format!("v{CURRENT_VERSION}");
        let mut details = h_flex()
            .debug_selector(|| "studio-status-details".into())
            .gap_4()
            .whitespace_nowrap()
            .child(
                div()
                    .id("studio-status-version")
                    .role(Role::Label)
                    .aria_label(version.clone())
                    .text_color(muted_on_tint(cx))
                    .child(version),
            );
        let metric = |label: &'static str, value: String| {
            h_flex().gap_1p5().child(label).child(numeric_font_in(
                div().text_color(cx.theme().foreground).child(value),
                cx,
            ))
        };
        if !tiny && let Some(data) = &self.overview {
            if width >= rem * 60. {
                details = details.child(metric(
                    tr("Total photos"),
                    number(data.summary.photos_total),
                ));
            }
            if let Some(bytes) = data.db_size_bytes {
                details = details.child(metric(tr("Database"), storage_size(bytes)));
            }
        }
        let mut accounts = Button::new("studio-accounts")
            .debug_selector(|| "studio-accounts".into())
            .ghost()
            .xsmall()
            .disabled(blocked)
            .on_click(on_open_accounts);
        if let Some(app) = &self.app {
            let mut services = h_flex()
                .debug_selector(|| "studio-status-services".into())
                .gap_4()
                .text_xs()
                .whitespace_nowrap();
            for (name, status) in [
                ("Weibo", app.auth.weibo_status),
                (tr("Google Photos"), app.auth.gp_auth_status),
            ] {
                let (icon, color) = match status {
                    ConnectionStatus::Configured => (IconName::CircleCheck, cx.theme().success),
                    ConnectionStatus::Checking => (IconName::Ellipsis, cx.theme().muted_foreground),
                    ConnectionStatus::Visitor => {
                        (IconName::CircleUser, cx.theme().muted_foreground)
                    }
                    _ => (IconName::TriangleAlert, cx.theme().warning),
                };
                let service = h_flex().gap_1p5();
                services = services.child(if tiny {
                    service
                        .child(Icon::new(icon).size_3p5().text_color(color))
                        .child(name)
                } else {
                    service
                        .child(div().size_1p5().rounded_full().bg(color))
                        .child(name)
                        .child(
                            div()
                                .text_color(muted_on_tint(cx))
                                .child(tr(status.label())),
                        )
                });
            }
            let summary = connection_summary(app);
            let (arrow, hover) =
                HoverIcon::from(IconName::ChevronRight).bind("studio-accounts", window, cx);
            let hint = tr("Credential status on this device");
            accounts = accounts
                .accessibility_label(format!("{hint}: {summary}"))
                .icon_tooltip(if tiny {
                    format!("{hint}\n{summary}")
                } else {
                    hint.to_owned()
                })
                .on_hover(hover)
                .child(services)
                .child(arrow.size_3());
        } else {
            accounts = accounts
                .label(tr("Checking Studio status…"))
                .tooltip(tr("Credential status on this device"));
        }
        StatusBar::new()
            .bg(w2g_studio_core::theme::rail_surface(cx))
            .h_6()
            .py_0()
            .px_5()
            .left(details)
            .right(accounts)
    }
}

fn connection_summary(app: &AppStateDto) -> String {
    message(
        "Weibo: {} · Google Photos: {}",
        &[
            &tr(app.auth.weibo_status.label()),
            &tr(app.auth.gp_auth_status.label()),
        ],
    )
}

impl DashboardPane {
    fn enter_panel(
        &self,
        ix: usize,
        panel: Stateful<Div>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::AnyElement {
        if self.overview.is_none() || cx.reduce_motion() {
            return panel.into_any_element();
        }
        let sample = motion::stagger_enter(
            format!("dash-panel-{}-{ix}", self.hydrated_epoch),
            ix,
            4,
            Duration::from_millis(36),
            point(gpui::Pixels::default(), window.rem_size() * 0.45),
            motion::enter_transition(cx),
            window,
            cx,
        );
        // Keep the selected range fully visible while the chart's bars rise.
        let panel = panel.when(ix != 0, |panel| panel.opacity(sample.opacity));
        MotionOffset::new(panel, sample.offset).into_any_element()
    }
}

impl Render for DashboardPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let overview = self.overview.as_ref().map(|data| &data.summary);
        let loading = overview.is_none() && self.reading_overview();
        let placeholder = cx.theme().skeleton;
        let viewport = content_viewport(window);
        let rem = window.rem_size();
        // Leave room for four grouped totals after the rail and workspace insets.
        let columns = if viewport.width >= rem * 50. { 4 } else { 2 };
        let wide = viewport.width >= px(900.) && columns == 4;
        let is_new = self.app.as_ref().is_some_and(|app| !app.db_exists);
        let empty_library = self
            .app
            .as_ref()
            .is_some_and(|app| app.album_count == 0 && app.config_error.is_none())
            && overview.is_some_and(|summary| summary.photos_total == 0);
        let compact = viewport.height < px(640.).max(rem * 40.) || empty_library;
        // Reserve space for the KPIs, wrapped controls and window chrome. Keep
        // the empty library's controls available without competing with setup.
        let plot_height = if empty_library {
            rem * 7.
        } else {
            (viewport.height - rem * 24.).clamp(rem * 7., CHART_PLOT_HEIGHT)
        };
        let mut body = v_flex()
            .id("dashboard-scroll")
            .debug_selector(|| "dashboard-workspace".into())
            .size_full()
            .gap_6()
            .px_5()
            .pt_4()
            .pb_5()
            .when(compact, |body| body.px_3().py_1p5().gap_2());
        if let Some(app) = &self.app {
            if let Some(error) = &app.config_error {
                body = body.child(Banner::new(
                    "dashboard-config-presence",
                    Alert::warning("dashboard-config-warning", error.clone())
                        .title(tr("Configuration parse warning")),
                ));
            }
            if is_new || empty_library {
                body = body.child(library_setup(&entity, app, cx));
            }
        }
        if let Some(error) = &self.overview_error {
            let entity = entity.clone();
            body = body.child(Banner::new(
                "dashboard-read-presence",
                v_flex()
                    .id("dashboard-overview-error")
                    .gap_2()
                    .child(
                        Alert::error("dashboard-read-error", error.clone())
                            .title(tr("Could not load dashboard")),
                    )
                    .child(
                        div().flex().child(
                            Button::new("retry-dashboard")
                                .label(tr("Retry"))
                                .icon(icons::REFRESH)
                                .debug_selector(|| "dashboard-retry-overview".to_owned())
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, Self::reload);
                                }),
                        ),
                    ),
            ));
        }
        body.when(!is_new, |body| {
            body.child(
                summary_strip(
                    self,
                    loading.then_some(placeholder),
                    columns,
                    compact,
                    window,
                    cx,
                )
                .when(empty_library, |strip| strip.text_color(muted_on_tint(cx))),
            )
            .child(
                div()
                    .flex()
                    .gap_8()
                    .when(compact, Styled::gap_4)
                    .items_stretch()
                    .when(!wide, Styled::flex_col)
                    .when(wide && compact && !empty_library, Styled::flex_grow_1)
                    .child(
                        self.enter_panel(
                            0,
                            self.chart(&entity, plot_height, compact, cx)
                                .when(wide, Styled::flex_1),
                            window,
                            cx,
                        ),
                    )
                    .child(
                        self.enter_panel(
                            1,
                            photo_status(
                                overview,
                                loading,
                                placeholder,
                                compact,
                                &entity,
                                window,
                                cx,
                            )
                            .when(wide, |status| {
                                status
                                    .w(gpui::relative(0.34))
                                    .min_w(gpui::rems(22.))
                                    .flex_none()
                            }),
                            window,
                            cx,
                        ),
                    ),
            )
        })
        .overflow_y_scrollbar()
    }
}

fn library_setup_step(
    index: &'static str,
    done: bool,
    title: &'static str,
    detail: String,
    cx: &App,
) -> Div {
    let fill = if done {
        cx.theme().success.opacity(0.14)
    } else {
        cx.theme().secondary
    };
    let ink = if done {
        cx.theme().success
    } else {
        cx.theme().foreground
    };
    h_flex()
        .flex_1()
        .min_w(gpui::rems(13.75))
        .items_start()
        .gap_3()
        .child(
            h_flex()
                .size_6()
                .flex_none()
                .justify_center()
                .rounded_full()
                .bg(fill)
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(ink)
                .when_else(
                    done,
                    |badge| {
                        badge
                            .debug_selector(move || format!("dashboard-setup-done-{index}"))
                            .child(Icon::new(IconName::Check).size_3p5())
                    },
                    |badge| badge.child(index),
                ),
        )
        .child(
            v_flex()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail),
                ),
        )
}

fn library_setup(entity: &Entity<DashboardPane>, app: &AppStateDto, cx: &App) -> GroupBox {
    let accounts_ready = app.auth.weibo_ok && app.auth.gp_auth_ok;
    let albums_ready = app.album_count > 0;
    let setup = entity.clone();
    let entity = entity.clone();
    let accounts_detail = connection_summary(app);
    let albums_btn = Button::new("dashboard-open-album-library")
        .when(accounts_ready, ButtonVariants::primary)
        .label(tr("Open album library"))
        .debug_selector(|| "dashboard-open-album-library".to_owned())
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| {
                cx.emit(StudioRoute::Workspace(Workspace::Albums));
            });
        })
        .hover_icon(IconName::FolderOpen);
    let accounts_btn = Button::new("setup-connections")
        .when(!accounts_ready, ButtonVariants::primary)
        .label(tr("Check accounts"))
        .debug_selector(|| "dashboard-check-connections".to_owned())
        .on_click(move |_, _, cx| {
            setup.update(cx, |_, cx| {
                cx.emit(StudioRoute::Settings(Section::Connections));
            });
        })
        .hover_icon(IconName::Network);
    GroupBox::new()
        .id("dashboard-library-setup")
        .content_style(
            gpui::StyleRefinement::default()
                .gap_6()
                .py_3()
                .text_color(cx.theme().foreground),
        )
        .child(
            h_flex()
                .flex_wrap()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_3()
                        .child(
                            h_flex()
                                .size_10()
                                .flex_none()
                                .justify_center()
                                .rounded_lg()
                                .bg(cx.theme().secondary)
                                .text_color(cx.theme().primary)
                                .child(Icon::new(IconName::FolderOpen).size_5()),
                        )
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap_0p5()
                                .child(section_title(tr("Set up your library")))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tr(
                                            "Follow these three steps before your first sync.",
                                        )),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(albums_btn)
                        .child(accounts_btn),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_stretch()
                .gap_6()
                .child(library_setup_step(
                    "1",
                    accounts_ready,
                    tr("Connect accounts"),
                    accounts_detail,
                    cx,
                ))
                .child(library_setup_step(
                    "2",
                    albums_ready,
                    tr("Create an album profile"),
                    tr("Add an album profile with its Weibo UIDs in Albums.").to_owned(),
                    cx,
                ))
                .child(library_setup_step(
                    "3",
                    false,
                    tr("Link album"),
                    tr("Link a Google Photos album in Profile.").to_owned(),
                    cx,
                )),
        )
}

pub fn render_activity(app: &AppStateDto, cx: &App) -> Div {
    let locked = app.external_lock_holder.is_some();
    let mut jobs = app.activity_jobs().peekable();
    let panel = || {
        v_flex()
            .rounded_lg()
            .bg(w2g_studio_core::theme::card_surface(cx))
            .border_1()
            .border_color(cx.theme().border)
            .p_3()
    };
    let jobs_panel = panel()
        .gap_3()
        .when(locked || jobs.peek().is_none(), |panel| {
            let (label, color) = if locked {
                (tr(super::EXTERNAL_LIBRARY_LOCK_REASON), cx.theme().warning)
            } else {
                (tr("No active jobs"), cx.theme().muted_foreground)
            };
            panel.child(Banner::new(
                "activity-status-presence",
                div()
                    .id("activity-job-status")
                    .debug_selector(|| "activity-job-status".into())
                    .role(Role::Status)
                    .aria_label(label)
                    .text_color(color)
                    .child(label),
            ))
        })
        .children(jobs.map(|job| active_job_row(job, cx)))
        .children(app.last_outcome.as_ref().map(|last| last_job_row(last, cx)));
    v_flex()
        .gap_3()
        .text_sm()
        .child(jobs_panel)
        .child(panel().child(render_schedules(app, cx)))
}

fn render_schedules(app: &AppStateDto, cx: &App) -> Stateful<Div> {
    let watch = &app.live_watch;
    let schedule = &app.schedule;
    let config_valid = app.config_error.is_none();
    let paused = tr("Paused by configuration");
    let unavailable = tr("No next run available");
    let watch_status = if !config_valid {
        paused.to_owned()
    } else if watch.enabled {
        message(
            "{} · Every {} min",
            &[&tr(watch.state.display_label()), &watch.interval_minutes],
        )
    } else {
        tr("Off").to_owned()
    };
    let sync = match (
        config_valid,
        schedule.auto_sync_enabled,
        schedule.next_sync_at.as_deref(),
    ) {
        (false, ..) => paused.to_owned(),
        (_, false, _) => tr("Off").to_owned(),
        (_, _, Some(due)) => format_local_schedule_stamp(due),
        _ => unavailable.to_owned(),
    };
    let cleanup = match (
        config_valid,
        schedule.auto_trash_enabled,
        schedule.cleanup_scope,
        schedule.next_trash_at.as_deref(),
    ) {
        (false, ..) => paused.to_owned(),
        (_, false, ..) => tr("Off").to_owned(),
        (_, _, None, _) => tr("Scope unavailable").to_owned(),
        (_, _, Some(scope), _) if scope.allowed_mode.is_none() => tr("Blocked").to_owned(),
        (_, _, _, Some(due)) => format_local_schedule_stamp(due),
        _ => unavailable.to_owned(),
    };
    let warning = cx.theme().warning;
    let line = |id: &'static str,
                label: &'static str,
                value: &str,
                indicator: Option<motion::LiveIndicator>| {
        h_flex()
            .id(id)
            .debug_selector(move || id.to_owned())
            .role(Role::Group)
            .aria_label(label)
            .gap_3()
            .justify_between()
            .child(
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .text_color(cx.theme().muted_foreground)
                    .when_some(indicator, |label, indicator| {
                        label.child(indicator.dot("dashboard-watch-pulse", cx))
                    })
                    .child(label),
            )
            .child(numeric_font_in(
                div()
                    .min_w_0()
                    .text_right()
                    .when(!config_valid, |value| value.text_color(warning))
                    .child(gpui::Text::new("value".into(), value.to_owned().into())),
                cx,
            ))
    };
    v_flex()
        .id("dashboard-schedules")
        .debug_selector(|| "dashboard-schedules".to_owned())
        .role(Role::Group)
        .aria_label(tr("Studio schedules (local time)"))
        .gap_2()
        .child(eyebrow(tr("Schedule (local time)"), cx))
        .child(line(
            "dashboard-watch-status",
            tr("Live Feed Watch"),
            &watch_status,
            motion::LiveIndicator::watch(app),
        ))
        .when(config_valid && watch.enabled, |rows| {
            rows.when_some(watch.next_check_at.as_deref(), |rows, due| {
                rows.child(line(
                    "dashboard-watch-next",
                    tr("Next check"),
                    &format_local_schedule_stamp(due),
                    None,
                ))
            })
            .when_some(watch.last_error.as_ref(), |rows, error| {
                rows.child(Banner::new(
                    "dashboard-watch-presence",
                    div()
                        .id("dashboard-watch-error")
                        .text_color(warning)
                        .child(gpui::Text::new("error".into(), error.clone().into())),
                ))
            })
        })
        .child(line("dashboard-sync-status", tr("Next sync"), &sync, None))
        .child(line(
            "dashboard-cleanup-status",
            tr("Next cleanup"),
            &cleanup,
            None,
        ))
}

pub(super) fn route_control(
    entity: &Entity<DashboardPane>,
    id: SharedString,
    label: String,
    route: StudioRoute,
    cx: &App,
) -> Button {
    let entity = entity.clone();
    Button::new(id.clone())
        .accessibility_id(id)
        .accessibility_label(label)
        .custom(
            ButtonCustomVariant::new(cx)
                .hover(card_hover_surface(cx))
                .active(cx.theme().list_active),
        )
        .h_auto()
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| cx.emit(route.clone()));
        })
}
