use super::view::route_control;
use super::{
    CHART_PLOT_HEIGHT, DashboardPane, PHOTO_STATUS_HEIGHT, PHOTO_STATUS_ROW_HEIGHT, RANGES,
};
use gpui::prelude::*;
use gpui::{App, Div, Entity, ParentElement, Role, Stateful, Styled, div, px};
use gpui_component::button::{Button, ButtonGroup};
use gpui_component::chart::{BarChart, PieChart};
use gpui_component::group_box::{GroupBox, GroupBoxVariants};
use gpui_component::skeleton::Skeleton;
use gpui_component::spinner::Spinner;
use gpui_component::{ActiveTheme, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use std::cmp::Reverse;
use w2g_db::queries::{OverviewSummary, UploadBucket};
use w2g_desktop::types::AppStateDto;
use w2g_studio_core::input::number;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::route::{PHOTO_STATUSES, StudioRoute, Workspace};
use w2g_studio_core::theme::{numeric_font_in, section_title};

impl DashboardPane {
    pub(super) fn chart(&self, entity: &Entity<Self>, cx: &App) -> GroupBox {
        let range_pane = entity.clone();
        let ranges = ButtonGroup::new("dashboard-chart-ranges")
            .small()
            .compact()
            .outline()
            .children(RANGES.into_iter().enumerate().map(|(ix, range)| {
                Button::new(("chart-range", ix))
                    .label(range.0)
                    .selected(range == self.range)
                    .aria_selected(range == self.range)
                    .debug_selector(move || format!("dashboard-chart-{}", range.0))
            }))
            .on_click(move |indices, _, cx| {
                if let Some(range) = indices.first().and_then(|&ix| RANGES.get(ix)).copied() {
                    range_pane.update(cx, |pane, cx| {
                        if pane.range != range {
                            pane.range = range;
                            pane.overview = None;
                            pane.load_overview(false, cx);
                            cx.notify();
                        }
                    });
                }
            });
        let mut plot = GroupBox::new()
            .outline()
            .id("dashboard-upload-activity")
            .h_full()
            .content_style(gpui::StyleRefinement::default().gap_3().flex_1())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(upload_activity_heading(
                        self.overview.is_some() && self.overview_task.is_some(),
                        cx,
                    ))
                    .child(ranges),
            );
        if self.overview_loading() {
            plot = plot.child(
                div()
                    .id("chart-loading")
                    .debug_selector(|| "chart-loading".to_owned())
                    .role(Role::Status)
                    .aria_label(tr("Loading activity…"))
                    .w_full()
                    .child(Skeleton::new().h(CHART_PLOT_HEIGHT).rounded_md()),
            );
        }
        if let Some(data) = &self.overview {
            plot = plot.child(render_uploads(&data.series.uploads_per_day, cx));
        }
        plot
    }
}

fn upload_activity_heading(refreshing: bool, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .gap_2()
        .child(section_title(tr("Upload activity")))
        .child(
            div()
                .id("dashboard-refresh-indicator")
                .size_3()
                .flex_none()
                .when(refreshing, |slot| {
                    slot.debug_selector(|| "dashboard-refresh-loading".to_owned())
                        .role(Role::Status)
                        .aria_label(tr("Loading activity…"))
                        .child(Spinner::new().xsmall().color(muted))
                }),
        )
}

pub(super) fn storage_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.;
    if mb >= 1_000_000. {
        format!("{:.2} TB", mb / 1_000_000.)
    } else if mb >= 1_000. {
        format!("{:.2} GB", mb / 1_000.)
    } else {
        format!("{mb:.1} MB")
    }
}

pub(super) fn backlog_eta(days: f64) -> String {
    if days < 1. / 24. {
        message("ETA {} min", &[&(days * 1440.).ceil().max(1.)])
    } else if days < 1. {
        message("ETA {} h", &[&format_args!("{:.1}", days * 24.)])
    } else {
        message("ETA {} d", &[&format_args!("{days:.1}")])
    }
}

pub(super) fn summary_cards(
    summary: Option<&OverviewSummary>,
    app: Option<&AppStateDto>,
    placeholder: Option<gpui::Hsla>,
    entity: &Entity<DashboardPane>,
    cx: &App,
) -> Div {
    let uploaded = summary.map(|s| count(s, "uploaded"));
    let pending = summary.map(|s| count(s, "pending"));
    let failed = summary.map(|s| count(s, "failed"));
    let filtered = summary.map(|s| {
        s.photos_by_status
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "uploaded" | "pending" | "trashed"))
            .map(|(_, value)| *value)
            .sum::<i64>()
    });
    let albums = summary
        .map(|s| number(s.albums_total))
        .or_else(|| app.map(|s| number(i64::try_from(s.album_count).unwrap_or_default())));
    let metrics = [
        (
            tr("Uploaded"),
            IconName::CircleCheck,
            cx.theme().success,
            uploaded.map(number),
            summary.map(|s| storage_size(u64::try_from(s.uploaded_bytes).unwrap_or_default())),
            summary.map(|s| {
                message(
                    "{} favorites · {}/{} live",
                    &[
                        &number(s.favorites),
                        &number(s.live.embedded),
                        &number(s.live.clips),
                    ],
                )
            }),
            StudioRoute::PhotosStatus("uploaded".into()),
        ),
        (
            tr("Pending"),
            IconName::Inbox,
            cx.theme().warning,
            pending.map(number),
            summary
                .filter(|s| count(s, "pending") > 0)
                .and_then(|s| s.backlog.eta_days)
                .map(backlog_eta),
            summary.map(|s| {
                message(
                    "{}/day · {} retrying",
                    &[
                        &format_args!("{:.1}", s.backlog.rate_per_day),
                        &number(s.pending.stuck),
                    ],
                )
            }),
            StudioRoute::PhotosStatus("pending".into()),
        ),
        (
            tr("Filtered & errors"),
            IconName::TriangleAlert,
            if failed.is_some_and(|n| n > 0) {
                cx.theme().danger
            } else {
                cx.theme().primary
            },
            filtered.map(number),
            failed.map(|n| message("{} failed", &[&number(n)])),
            summary.map(|s| {
                message(
                    "{} captioned · {} missing · {} errors",
                    &[
                        &number(s.captions.applied),
                        &number(s.captions.missing),
                        &number(s.captions.failed),
                    ],
                )
            }),
            StudioRoute::Workspace(Workspace::Issues),
        ),
        (
            tr("Albums"),
            IconName::FolderOpen,
            cx.theme().primary,
            albums,
            None,
            summary.map(|s| source_accounts(s.users_total)),
            StudioRoute::Workspace(Workspace::Albums),
        ),
    ];
    let cards = metrics.into_iter().enumerate().map(
        |(ix, (label, icon, color, value, badge, detail, route))| {
            let detail = detail.unwrap_or_default();
            let (title, value_row) =
                metric_display(label, value, badge, &detail, color, placeholder, cx);
            // Keep the entire KPI a single focusable route. The Kit surface
            // is transparent so the wrapper's hover and focus stay visible.
            route_control(entity, format!("metric-{label}"), title, route, cx)
                .debug_selector(move || format!("dashboard-metric-{ix}"))
                .flex_1()
                .min_w(px(175.))
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border.opacity(0.))
                .child(
                    GroupBox::new()
                        .outline()
                        .id(("dashboard-kpi", ix))
                        .h_full()
                        .content_style(gpui::StyleRefinement::default().gap_2().p_3().flex_1())
                        .child(metric_heading(label, icon, color, cx))
                        .child(value_row)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(detail),
                        ),
                )
        },
    );
    div()
        .flex()
        .flex_wrap()
        .items_stretch()
        .gap_3()
        .children(cards)
}

fn source_accounts(count: i64) -> String {
    let key = if count == 1 {
        "{} source account"
    } else {
        "{} source accounts"
    };
    message(key, &[&number(count)])
}

fn metric_heading(label: &'static str, icon: IconName, color: gpui::Hsla, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .text_sm()
        .child(
            h_flex()
                .size_7()
                .justify_center()
                .rounded_md()
                .bg(color.opacity(0.12))
                .text_color(color)
                .child(Icon::new(icon).size_4()),
        )
        .child(div().flex_1().child(label))
        .child(
            Icon::new(IconName::ChevronRight)
                .size_4()
                .text_color(cx.theme().muted_foreground),
        )
}

fn metric_display(
    label: &str,
    value: Option<String>,
    badge: Option<String>,
    detail: &str,
    color: gpui::Hsla,
    placeholder: Option<gpui::Hsla>,
    cx: &App,
) -> (String, Div) {
    if let Some(fill) = placeholder.filter(|_| value.is_none()) {
        return (
            format!("{label}. {}", tr("Checking Studio status…")),
            h_flex()
                .h_8()
                .child(div().w(px(72.)).h_4().rounded_md().bg(fill)),
        );
    }
    let value = value.unwrap_or_else(|| "—".into());
    let title = format!(
        "{label}: {value}. {} {detail}",
        badge.as_deref().unwrap_or_default()
    );
    (title, metric_value(value, badge, color, cx))
}

fn metric_value(value: String, badge: Option<String>, color: gpui::Hsla, cx: &App) -> Div {
    h_flex()
        .flex_wrap()
        .justify_between()
        .gap_1()
        .child(display_number(value, cx))
        .when_some(badge, |row, text| {
            row.child(numeric_font_in(
                div()
                    .rounded_md()
                    .px_1p5()
                    .py_0p5()
                    .bg(color.opacity(0.12))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(color)
                    .child(text),
                cx,
            ))
        })
}

fn display_number(value: String, cx: &App) -> Div {
    numeric_font_in(
        div()
            .text_2xl()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(value),
        cx,
    )
}

pub(super) fn count(summary: &OverviewSummary, key: &str) -> i64 {
    summary.photos_by_status.get(key).copied().unwrap_or(0)
}

fn status_color(key: &str, cx: &App) -> gpui::Hsla {
    match key {
        "uploaded" => cx.theme().success,
        "pending" => cx.theme().warning,
        "failed" => cx.theme().danger,
        "no_face" => cx.theme().blue,
        "duplicate" => cx.theme().magenta,
        "multi_face" => cx.theme().cyan,
        "invalid_ratio" => cx.theme().yellow_light,
        "gif" => cx.theme().blue_light,
        _ => cx.theme().muted_foreground,
    }
}

pub(super) fn photo_status(
    summary: Option<&OverviewSummary>,
    loading: bool,
    placeholder: gpui::Hsla,
    entity: &Entity<DashboardPane>,
    cx: &App,
) -> Div {
    let wrapper = v_flex().debug_selector(|| "dashboard-photo-status".to_owned());
    let widget = GroupBox::new()
        .outline()
        .id("dashboard-status-panel")
        .flex_1()
        .content_style(gpui::StyleRefinement::default().gap_2().flex_1())
        .child(section_title(tr("Photo status")));
    let Some(summary) = summary else {
        if loading {
            return wrapper.child(widget.child(photo_status_placeholder(placeholder)));
        }
        return wrapper.child(
            widget.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("No status data yet.")),
            ),
        );
    };
    let mut rows: Vec<_> = summary
        .photos_by_status
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(key, count)| (key.as_str(), *count))
        .collect();
    for required in ["uploaded", "pending", "failed"] {
        if !rows.iter().any(|(key, _)| *key == required) {
            rows.push((required, 0));
        }
    }
    rows.sort_by_key(|(_, total)| Reverse(*total));
    let total = summary.photos_total;
    let slices = rows
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(key, n)| (*n as f32, status_color(key, cx)));
    wrapper.child(
        widget
            .child(
                v_flex()
                    .relative()
                    .h(PHOTO_STATUS_HEIGHT)
                    .items_center()
                    .justify_center()
                    .when(total > 0, |ring| {
                        ring.child(
                            div().absolute().inset_0().child(
                                PieChart::new(slices)
                                    .value(|(n, _)| *n)
                                    .color(|(_, color)| *color)
                                    .appear(false)
                                    .interactive(false)
                                    .inner_radius_ratio(0.84)
                                    .outer_radius(90.),
                            ),
                        )
                    })
                    .child(
                        display_number(number(total), cx)
                            .when(total >= 10_000_000, Styled::text_lg),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("Total photos")),
                    ),
            )
            .child(v_flex().children(rows.into_iter().map(|(key, count)| {
                let percent = 100.0 * count as f64 / total.max(1) as f64;
                let share = if count > 0 && percent < 0.1 {
                    "<0.1%".to_owned()
                } else {
                    format!("{percent:.1}%")
                };
                let status = PHOTO_STATUSES
                    .iter()
                    .find(|(id, _)| *id == key)
                    .map_or(key, |(_, label)| tr(label));
                let count = number(count);
                route_control(
                    entity,
                    format!("photo-status-{key}"),
                    format!("{status}: {count} ({share})"),
                    StudioRoute::PhotosStatus(key.into()),
                    cx,
                )
                .flex()
                .items_center()
                .gap_2()
                .px_1p5()
                .min_h(PHOTO_STATUS_ROW_HEIGHT)
                .rounded_md()
                .border_1()
                .border_color(gpui::transparent_black())
                .text_sm()
                .child(div().size_2().rounded_full().bg(status_color(key, cx)))
                .child(div().flex_1().child(status.to_owned()))
                .child(numeric_font_in(div().text_xs().child(count), cx))
                .child(numeric_font_in(
                    div()
                        .text_right()
                        .w(px(54.))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(share),
                    cx,
                ))
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size_3()
                        .text_color(cx.theme().muted_foreground),
                )
            }))),
    )
}

fn photo_status_placeholder(fill: gpui::Hsla) -> Stateful<Div> {
    v_flex()
        .id("photo-status-loading")
        .debug_selector(|| "photo-status-loading".to_owned())
        .role(Role::Status)
        .aria_label(tr("Checking Studio status…"))
        .gap_2()
        .child(
            v_flex()
                .h(PHOTO_STATUS_HEIGHT)
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(px(128.))
                        .rounded_full()
                        .border_4()
                        .border_color(fill),
                ),
        )
        .child(v_flex().children((0..3).map(|_| {
            h_flex()
                .w_full()
                .h(PHOTO_STATUS_ROW_HEIGHT)
                .px_1()
                .child(div().w(px(72.)).h_2().rounded_md().bg(fill))
        })))
}

/// Describe every plotted upload slot without requiring pointer hover.
fn upload_chart_label(buckets: &[UploadBucket]) -> String {
    let mut label = tr("Upload activity").to_owned();
    for bucket in buckets {
        use std::fmt::Write as _;
        let kept = bucket.count.max(0);
        let _ = write!(
            label,
            "; {} · {}: {}",
            bucket.day,
            tr("Uploaded"),
            number(kept)
        );
    }
    label
}

pub(super) const fn upload_tick_count(peak: i64) -> usize {
    // BarChart::nice_extent chooses steps from [1, 2, 2.5, 5, 10] * 10^n.
    // Choose a tick count that keeps every Y-axis step an exact integer for
    // small peaks (1, 2, 9, 10 would otherwise round fractional ticks).
    match peak {
        1 => 2,
        2 => 3,
        9 | 10 => 6,
        _ => 5,
    }
}

fn upload_chart(
    buckets: &[UploadBucket],
    peak: i64,
    cx: &App,
) -> BarChart<UploadBucket, String, f64> {
    let color = cx.theme().success;
    BarChart::new(buckets.iter().cloned())
        .id("dashboard-upload-bar-chart")
        .appear(false)
        .band(|bucket: &UploadBucket| bucket.day.get(5..).unwrap_or(&bucket.day).to_owned())
        .value(|bucket: &UploadBucket| bucket.count.max(0) as f64)
        .name(tr("Uploaded"))
        .fill(move |_, _, _, _| color)
        .corner_radii(gpui::Corners {
            top_left: px(4.),
            top_right: px(4.),
            bottom_right: px(0.),
            bottom_left: px(0.),
        })
        .padding_inner(0.32)
        .padding_outer(0.45)
        .max_band_width(px(32.))
        .band_tick_count(3)
        .value_axis(true)
        .value_tick_count(upload_tick_count(peak))
        .value_tick_format(|value| number(value.round() as i64))
        .accessibility_label(upload_chart_label(buckets))
        .tooltip_title(|bucket| bucket.day.clone().into())
        .tooltip_value(|bucket, _| number(bucket.count.max(0)).into())
}

fn render_uploads(buckets: &[UploadBucket], cx: &App) -> gpui::AnyElement {
    let peak = buckets
        .iter()
        .map(|bucket| bucket.count.max(0))
        .max()
        .unwrap_or(0);
    if peak == 0 {
        let reason = tr("No activity in this range.");
        return v_flex()
            .id("chart-settled-empty")
            .debug_selector(|| "chart-settled-empty".to_owned())
            .role(Role::Status)
            .aria_label(reason)
            .flex_1()
            .min_h(CHART_PLOT_HEIGHT)
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_dashed()
            .border_color(cx.theme().border)
            .p_6()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(reason)
            .into_any_element();
    }
    div()
        .debug_selector(|| "dashboard-upload-plot".to_owned())
        .w_full()
        .h(CHART_PLOT_HEIGHT)
        .child(upload_chart(buckets, peak, cx))
        .into_any_element()
}
