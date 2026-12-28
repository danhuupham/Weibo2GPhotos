use super::metrics::{photo_status, storage_size, summary_cards};
use super::{CHART_PLOT_HEIGHT, DashboardPane};
use crate::activity::{active_job_row, last_job_row};
use gpui::prelude::*;
use gpui::{
    App, Context, Div, ElementId, Entity, IntoElement, ParentElement, Render, Role, Stateful,
    Styled, Window, div, px,
};
use gpui_component::alert::Alert;
use gpui_component::button::Button;
use gpui_component::group_box::{GroupBox, GroupBoxVariants};
use gpui_component::scroll::ScrollableElement;
use gpui_component::{ActiveTheme, Icon, IconName, h_flex, v_flex};
use w2g_desktop::types::{AppStateDto, ConnectionStatus};
use w2g_studio_core::input::content_viewport;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::route::{SettingsSection as Section, StudioRoute, Workspace};
use w2g_studio_core::theme::{eyebrow, muted_on_tint, numeric_font_in, paint_scope, section_title};

impl DashboardPane {
    fn compact_connections(
        &self,
        on_open_accounts: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Div {
        let dot = self.app.as_ref().and_then(|app| {
            let checking = matches!(app.auth.weibo_status, ConnectionStatus::Checking)
                || matches!(app.auth.gp_auth_status, ConnectionStatus::Checking);
            if checking {
                return None;
            }
            let attention = !matches!(
                app.auth.weibo_status,
                ConnectionStatus::Configured | ConnectionStatus::Visitor
            ) || !matches!(app.auth.gp_auth_status, ConnectionStatus::Configured);
            Some(if attention {
                cx.theme().warning
            } else {
                cx.theme().success
            })
        });
        let status_summary = self.app.as_ref().map_or_else(
            || tr("Checking Studio status…").to_owned(),
            |app| {
                message(
                    "Weibo: {} · Google Photos: {}",
                    &[
                        &tr(app.auth.weibo_status.label()),
                        &tr(app.auth.gp_auth_status.label()),
                    ],
                )
            },
        );
        let hover = cx.theme().sidebar_accent;
        let tooltip_text = status_summary.clone();
        // Keep the toolbar's Tab order stable. Accounts is also in Settings and Quick Launcher.
        v_flex()
            .w_full()
            .items_center()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                h_flex()
                    .id("rail-connections-compact")
                    .role(Role::Button)
                    .aria_label(format!("{}: {status_summary}", tr("Accounts")))
                    .h_8()
                    .px_1p5()
                    .gap_1()
                    .justify_center()
                    .rounded_md()
                    .hover(move |style| style.bg(hover))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tooltip_text.clone())
                            .build(window, cx)
                    })
                    .on_click(on_open_accounts)
                    .child(Icon::new(IconName::Network).size_4())
                    .children(dot.map(|color| div().size_1p5().rounded_full().bg(color))),
            )
    }

    pub fn connections(
        &self,
        compact: bool,
        on_open_accounts: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Div {
        if compact {
            return self.compact_connections(on_open_accounts, cx);
        }
        let hover = cx.theme().sidebar_accent;
        let mut trigger = v_flex()
            .id("rail-connections")
            .role(Role::Button)
            .aria_label(tr("Accounts"))
            .w_full()
            .gap_3()
            .px_1p5()
            .py_2()
            .rounded_md()
            .hover(move |style| style.bg(hover))
            .on_click(on_open_accounts)
            .text_sm()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr("Connections")),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size_3()
                            .text_color(cx.theme().muted_foreground),
                    ),
            );
        if let Some(app) = &self.app {
            for (name, status) in [
                ("Weibo", app.auth.weibo_status),
                (tr("Google Photos"), app.auth.gp_auth_status),
            ] {
                let color = match status {
                    ConnectionStatus::Configured => cx.theme().success,
                    ConnectionStatus::Checking | ConnectionStatus::Visitor => {
                        cx.theme().muted_foreground
                    }
                    _ => cx.theme().warning,
                };
                trigger = trigger.child(
                    v_flex().child(name).child(
                        h_flex()
                            .gap_1p5()
                            .child(div().size_1p5().rounded_full().bg(color))
                            .child(
                                div()
                                    .text_color(muted_on_tint(cx))
                                    .child(tr(status.label())),
                            ),
                    ),
                );
            }
        }
        let mut footer = v_flex()
            .w_full()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .child(trigger);
        if let Some(bytes) = self.overview.as_ref().and_then(|data| data.db_size_bytes) {
            footer = footer.child(
                h_flex()
                    .justify_between()
                    .px_1p5()
                    .text_sm()
                    .text_color(muted_on_tint(cx))
                    .child(tr("Database"))
                    .child(numeric_font_in(div().child(storage_size(bytes)), cx)),
            );
        }
        footer
    }
}

impl Render for DashboardPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let overview = self.overview.as_ref().map(|data| &data.summary);
        let loading = self.overview_loading();
        let placeholder = cx.theme().skeleton;
        let viewport = content_viewport(window);
        let wide = viewport.width >= px(900.);
        // Keep the proven compact footprint at large text sizes; the new cap
        // limits sparse charts on roomy desktops without obscuring their ticks.
        let rem = window.rem_size();
        let plot_height = (viewport.height - rem * 26.).clamp(rem * 7., CHART_PLOT_HEIGHT);
        let is_new = self.app.as_ref().is_some_and(|app| !app.db_exists);
        let mut body = v_flex().gap_4().px_5().pt_4().pb_5();
        if let Some(app) = &self.app {
            if let Some(error) = &app.config_error {
                body = body.child(
                    Alert::warning("dashboard-config-warning", error.clone())
                        .title(tr("Configuration parse warning")),
                );
            }
            if is_new
                || (app.album_count == 0
                    && app.config_error.is_none()
                    && overview.is_some_and(|s| s.photos_total == 0))
            {
                body = body.child(library_setup(&entity, app, cx));
            }
        }
        if let Some(error) = &self.overview_error {
            let entity = entity.clone();
            body = body.child(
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
                                .debug_selector(|| "dashboard-retry-overview".to_owned())
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, Self::reload);
                                }),
                        ),
                    ),
            );
        }
        div()
            .id("dashboard-scroll")
            .debug_selector(|| "dashboard-workspace".into())
            .size_full()
            .child(body.when(!is_new, |body| {
                body.child(summary_cards(
                    overview,
                    self.app.as_ref(),
                    loading.then_some(placeholder),
                    &entity,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .gap_4()
                        .when_else(wide, Styled::items_start, Styled::flex_col)
                        .child(
                            v_flex()
                                .when(wide, Styled::flex_1)
                                .min_w_0()
                                .child(self.chart(&entity, plot_height, cx)),
                        )
                        .child(
                            photo_status(overview, loading, placeholder, &entity, cx).when(
                                wide,
                                |status| {
                                    status
                                        .w(gpui::relative(0.34))
                                        .min_w(gpui::rems(18.))
                                        .flex_none()
                                },
                            ),
                        ),
                )
            }))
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
        .min_w(px(220.))
        .items_start()
        .gap_3()
        .py_2()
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
    let accounts_detail = message(
        "Weibo: {} · Google Photos: {}",
        &[
            &tr(app.auth.weibo_status.label()),
            &tr(app.auth.gp_auth_status.label()),
        ],
    );
    let albums_btn = Button::new("dashboard-open-album-library")
        .icon(IconName::FolderOpen)
        .label(tr("Open album library"))
        .debug_selector(|| "dashboard-open-album-library".to_owned())
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| {
                cx.emit(StudioRoute::Workspace(Workspace::Albums));
            });
        });
    let accounts_btn = Button::new("setup-connections")
        .icon(IconName::Network)
        .label(tr("Check accounts"))
        .debug_selector(|| "dashboard-check-connections".to_owned())
        .on_click(move |_, _, cx| {
            setup.update(cx, |_, cx| {
                cx.emit(StudioRoute::Settings(Section::Connections));
            });
        });
    GroupBox::new()
        .fill()
        .id("dashboard-library-setup")
        .content_style(gpui::StyleRefinement::default().gap_4().p_5())
        .child(
            h_flex()
                .flex_wrap()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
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
                .gap_3()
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
                    tr("Create an album"),
                    tr("Add a local title and Weibo UIDs in Albums.").to_owned(),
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
    v_flex()
        .gap_4()
        .text_sm()
        .when(locked || jobs.peek().is_none(), |panel| {
            let (label, color) = if locked {
                (tr(super::EXTERNAL_LIBRARY_LOCK_REASON), cx.theme().warning)
            } else {
                (tr("No active jobs"), cx.theme().muted_foreground)
            };
            panel.child(
                div()
                    .id("activity-job-status")
                    .debug_selector(|| "activity-job-status".into())
                    .role(Role::Status)
                    .aria_label(label)
                    .text_color(color)
                    .child(label),
            )
        })
        .children(jobs.map(active_job_row))
        .children(app.last_outcome.as_ref().map(|last| last_job_row(last, cx)))
        .child(render_schedules(app, cx))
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
        (false, ..) => paused,
        (_, false, _) => tr("Off"),
        (_, _, Some(due)) => due,
        _ => unavailable,
    };
    let cleanup = match (
        config_valid,
        schedule.auto_trash_enabled,
        schedule.cleanup_scope,
        schedule.next_trash_at.as_deref(),
    ) {
        (false, ..) => paused,
        (_, false, ..) => tr("Off"),
        (_, _, None, _) => tr("Scope unavailable"),
        (_, _, Some(scope), _) if scope.allowed_mode.is_none() => tr("Blocked"),
        (_, _, _, Some(due)) => due,
        _ => unavailable,
    };
    let warning = cx.theme().warning;
    let line = |id: &'static str, label: &'static str, value: &str| {
        h_flex()
            .id(id)
            .debug_selector(move || id.to_owned())
            .role(Role::Group)
            .aria_label(label)
            .gap_3()
            .justify_between()
            .child(
                div()
                    .flex_none()
                    .text_color(cx.theme().muted_foreground)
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
        .aria_label(tr("Studio schedules"))
        .border_t_1()
        .border_color(cx.theme().border)
        .pt_4()
        .gap_2()
        .child(eyebrow(tr("Schedule"), cx))
        .child(line(
            "dashboard-watch-status",
            tr("Live Feed Watch"),
            &watch_status,
        ))
        .when(config_valid && watch.enabled, |rows| {
            rows.when_some(watch.next_check_at.as_deref(), |rows, due| {
                rows.child(line("dashboard-watch-next", tr("Next check"), due))
            })
            .when_some(watch.last_error.as_ref(), |rows, error| {
                rows.child(
                    div()
                        .id("dashboard-watch-error")
                        .text_color(warning)
                        .child(gpui::Text::new("error".into(), error.clone().into())),
                )
            })
        })
        .child(line("dashboard-sync-status", tr("Next sync"), sync))
        .child(line(
            "dashboard-cleanup-status",
            tr("Next cleanup"),
            cleanup,
        ))
}

pub(super) fn route_control(
    entity: &Entity<DashboardPane>,
    id: impl Into<ElementId>,
    label: String,
    route: StudioRoute,
    cx: &App,
) -> Stateful<Div> {
    let entity = entity.clone();
    let hover = cx.theme().foreground.opacity(0.065);
    let selected = cx.theme().list_active;
    let accent = cx.theme().primary;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .focusable()
        .tab_index(0)
        // GPUI maps an unmodified Enter/Space press and release into a click
        // for a focused control. A separate key-down handler can route twice.
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| cx.emit(route.clone()));
        })
        .hover(move |style| style.bg(hover))
        .focus(move |style| style.bg(selected))
        .focus_visible(move |style| style.border_color(accent))
}
