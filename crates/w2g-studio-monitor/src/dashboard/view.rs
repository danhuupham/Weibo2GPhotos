use super::metrics::{photo_status, storage_size, summary_cards};
use super::{CHART_PLOT_HEIGHT, DashboardPane};
use crate::activity::{active_job_row, last_job_row};
use gpui::prelude::*;
use gpui::{
    App, Context, Div, ElementId, Entity, IntoElement, ParentElement, Render, Role, Stateful,
    Styled, Window, div, px,
};
use gpui_component::alert::Alert;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::group_box::{GroupBox, GroupBoxVariants};
use gpui_component::scroll::ScrollableElement;
use gpui_component::status_bar::StatusBar;
use gpui_component::{ActiveTheme, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use w2g_desktop::types::{AppStateDto, ConnectionStatus};
use w2g_studio_core::input::{content_viewport, number};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::route::{SettingsSection as Section, StudioRoute, Workspace};
use w2g_studio_core::theme::{
    card_hover_surface, card_surface, eyebrow, muted_on_tint, numeric_font_in, paint_scope,
    section_title,
};

impl DashboardPane {
    pub fn status_bar(
        &self,
        width: gpui::Pixels,
        blocked: bool,
        on_open_accounts: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> StatusBar {
        // Budget the bar after the rail, allowing for long localized statuses at larger zoom.
        let rem = cx.theme().font_size;
        let tiny = width < rem * 48.;
        let mut details = h_flex()
            .debug_selector(|| "studio-status-details".into())
            .gap_4()
            .whitespace_nowrap()
            .child(
                div()
                    .text_color(muted_on_tint(cx))
                    .child(concat!("v", env!("CARGO_PKG_VERSION"))),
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
            .tooltip(tr("Credential status on this device"))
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
            accounts = accounts
                .accessibility_label(format!(
                    "{}: {summary}",
                    tr("Credential status on this device")
                ))
                .when(tiny, |button| {
                    button.tooltip(format!(
                        "{}\n{summary}",
                        tr("Credential status on this device")
                    ))
                })
                .child(services)
                .child(Icon::new(IconName::ChevronRight).size_3());
        } else {
            accounts = accounts.label(tr("Checking Studio status…"));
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

impl Render for DashboardPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let overview = self.overview.as_ref().map(|data| &data.summary);
        let loading = self.overview_loading();
        let placeholder = cx.theme().skeleton;
        let viewport = content_viewport(window);
        let wide = viewport.width >= px(900.);
        let rem = window.rem_size();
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
            .gap_4()
            .px_5()
            .pt_4()
            .pb_5()
            .when(compact, |body| body.px_3().py_1p5().gap_2());
        if let Some(app) = &self.app {
            if let Some(error) = &app.config_error {
                body = body.child(
                    Alert::warning("dashboard-config-warning", error.clone())
                        .title(tr("Configuration parse warning")),
                );
            }
            if is_new || empty_library {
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
        body.when(!is_new, |body| {
            body.child(
                summary_cards(
                    overview,
                    self.app.as_ref(),
                    loading.then_some(placeholder),
                    compact,
                    &entity,
                    cx,
                )
                .when(empty_library, |cards| cards.text_color(muted_on_tint(cx))),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .items_stretch()
                    .when(!wide, Styled::flex_col)
                    .when(wide && compact && !empty_library, Styled::flex_grow_1)
                    .child(
                        self.chart(&entity, plot_height, compact, cx)
                            .when(wide, Styled::flex_1),
                    )
                    .child(
                        photo_status(overview, loading, placeholder, compact, &entity, window, cx)
                            .when(wide, |status| {
                                status
                                    .w(gpui::relative(0.34))
                                    .min_w(gpui::rems(22.))
                                    .flex_none()
                            }),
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
        .p_3()
        .rounded_lg()
        .bg(card_surface(cx))
        .border_1()
        .border_color(cx.theme().border)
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
        .icon(IconName::FolderOpen)
        .label(tr("Open album library"))
        .debug_selector(|| "dashboard-open-album-library".to_owned())
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| {
                cx.emit(StudioRoute::Workspace(Workspace::Albums));
            });
        });
    let accounts_btn = Button::new("setup-connections")
        .when(!accounts_ready, ButtonVariants::primary)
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
    let hover = card_hover_surface(cx);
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
