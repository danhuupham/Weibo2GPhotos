use super::view::route_control;
use super::{CHART_PLOT_HEIGHT, DashboardPane, RANGES};
use gpui::prelude::*;
use gpui::{
    App, Context, Div, ElementId, Entity, ParentElement, Pixels, Role, SharedString, Stateful,
    Styled, Window, div, point, px, rems,
};
use gpui_component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_component::chart::BarChart;
use gpui_component::skeleton::Skeleton;
use gpui_component::spinner::Spinner;
use gpui_component::{ActiveTheme, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use std::cmp::Reverse;
use w2g_db::queries::{OverviewSummary, UploadBucket, upload_step_minutes, upload_window_minutes};
use w2g_studio_core::input::number;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, HoverIcon, MotionOffset};
use w2g_studio_core::route::{PHOTO_STATUSES, StudioRoute, Workspace};
use w2g_studio_core::theme::{
    card_hover_surface, card_surface, muted_on_tint, numeric_font_in, recessed_well_surface,
    section_title, segmented_active_surface, segmented_track_surface,
};

mod status_ring;
use status_ring::{StatusHover, StatusRing, StatusSlice};

// Put the outline on the flex item itself so both panels stretch with the row.
fn dashboard_panel(id: &'static str, compact: bool, cx: &App) -> Stateful<Div> {
    v_flex()
        .id(id)
        .debug_selector(move || id.into())
        .min_w_0()
        .gap_4()
        .p_4()
        .when(compact, |panel| {
            panel.gap_1().p_2().line_height(gpui::relative(1.25))
        })
        .rounded_lg()
        .bg(card_surface(cx))
        .border_1()
        .border_color(cx.theme().border)
        .text_color(cx.theme().group_box_foreground)
}

impl DashboardPane {
    pub(super) fn chart(
        &self,
        entity: &Entity<Self>,
        height: Pixels,
        compact: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let range_pane = entity.clone();
        let accent = cx.theme().list_highlight_foreground;
        let ranges = ButtonGroup::new("dashboard-chart-ranges")
            .small()
            .ghost()
            .flex_none()
            .p_0p5()
            .gap_0p5()
            .rounded_lg()
            .bg(segmented_track_surface(cx))
            .children(RANGES.into_iter().map(|range @ (label, days, hours)| {
                let selected = range == self.range;
                let step = upload_step_minutes(upload_window_minutes(days, hours));
                let hint = match hours {
                    Some(hours) => message("{} hours · {} min per bar", &[&hours, &step]),
                    None => message("{} days · {} h per bar", &[&days, &(step / 60)]),
                };
                Button::new(label)
                    .w_10()
                    .h_7()
                    .px_1()
                    .rounded_md()
                    .tooltip(hint)
                    .selected(selected)
                    .aria_selected(selected)
                    .when_else(
                        selected,
                        |button| {
                            // Retain a tinted rim around the raised, high-contrast selection.
                            button
                                .accessibility_label(label)
                                .p_0p5()
                                .bg(cx.theme().muted.blend(accent.opacity(0.16)))
                                .text_color(cx.theme().foreground)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(
                                    h_flex()
                                        .size_full()
                                        .justify_center()
                                        .rounded_sm()
                                        .bg(segmented_active_surface(cx))
                                        .child(label),
                                )
                        },
                        |button| button.label(label),
                    )
                    .debug_selector(move || format!("dashboard-chart-{label}"))
            }))
            .on_click(move |indices, _, cx| {
                if let Some(range) = indices.first().and_then(|&ix| RANGES.get(ix)).copied() {
                    range_pane.update(cx, |pane, cx| {
                        if pane.range != range {
                            pane.range = range;
                            pane.load_overview(false, cx);
                            cx.notify();
                        }
                    });
                }
            });
        let series = self.chart_series();
        let loading = series.is_none() && self.reading_overview();
        let total = series.map(|data| {
            data.uploads_per_day
                .iter()
                .fold(0_i64, |sum, bucket| sum.saturating_add(bucket.count.max(0)))
        });
        let mut plot = dashboard_panel("dashboard-upload-activity", compact, cx)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(upload_activity_heading(
                        series.is_some() && self.overview_task.is_some(),
                        cx,
                    ))
                    .child(ranges),
            )
            .child(range_total(total, loading, cx));
        if loading {
            plot = plot.child(
                div()
                    .id("chart-loading")
                    .debug_selector(|| "chart-loading".to_owned())
                    .role(Role::Status)
                    .aria_label(tr("Loading activity…"))
                    .w_full()
                    .child(Skeleton::new().h(height).rounded_md()),
            );
        }
        if let Some(series) = series {
            plot = plot.child(render_uploads(
                &series.uploads_per_day,
                self.range,
                height,
                cx,
            ));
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

// The selected interval is a chart annotation, not another library KPI.
// Keep the same line height when absent, loading, or settled.
fn range_total(total: Option<i64>, loading: bool, cx: &App) -> Stateful<Div> {
    let label = tr("Uploaded in this range");
    let value = total.map(number).unwrap_or_else(|| "—".into());
    let accessible = if loading {
        format!("{label}. {}", tr("Loading activity…"))
    } else {
        format!("{label}: {value}")
    };
    h_flex()
        .id("dashboard-range-total")
        .debug_selector(|| "dashboard-range-total".into())
        .role(Role::Group)
        .aria_label(accessible)
        .h_6()
        .gap_2()
        .text_sm()
        .child(div().text_color(cx.theme().muted_foreground).child(label))
        .when_else(
            loading,
            |row| row.child(div().w_12().h_3().rounded_sm().bg(cx.theme().skeleton)),
            |row| {
                row.child(
                    numeric_font_in(div(), cx)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(value),
                )
            },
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
    pane: &DashboardPane,
    placeholder: Option<gpui::Hsla>,
    compact: bool,
    window: &mut Window,
    cx: &mut Context<'_, DashboardPane>,
) -> Div {
    let entity = cx.entity();
    let summary = pane.overview.as_ref().map(|data| &data.summary);
    let uploaded = summary.map(|s| count(s, "uploaded"));
    let pending = summary.map(|s| count(s, "pending"));
    let failed = summary.map(|s| count(s, "failed"));
    let filtered = summary.map(|s| {
        s.photos_by_status
            .iter()
            .filter(|(key, _)| {
                !matches!(key.as_str(), "uploaded" | "pending" | "failed" | "trashed")
            })
            .map(|(_, value)| *value)
            .sum::<i64>()
    });
    let albums = summary.map(|s| s.albums_total).or_else(|| {
        pane.app
            .as_ref()
            .map(|s| i64::try_from(s.album_count).unwrap_or_default())
    });
    let metrics = [
        (
            "dashboard-metric-uploaded",
            tr("Uploaded total"),
            IconName::CircleCheck,
            cx.theme().muted_foreground,
            uploaded,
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
            "dashboard-metric-pending",
            tr("Pending"),
            IconName::Inbox,
            if pending.is_some_and(|n| n > 0) {
                cx.theme().warning
            } else {
                cx.theme().muted_foreground
            },
            pending,
            summary
                .filter(|s| count(s, "pending") > 0)
                .and_then(|s| s.backlog.eta_days)
                .map(backlog_eta),
            summary.map(|s| {
                message(
                    "{}/day · {} retrying",
                    &[
                        &daily_rate(s.backlog.rate_per_day),
                        &number(s.pending.stuck),
                    ],
                )
            }),
            StudioRoute::PhotosStatus("pending".into()),
        ),
        (
            "dashboard-metric-failed",
            tr("Failed photos"),
            IconName::TriangleAlert,
            if failed.is_some_and(|n| n > 0) {
                cx.theme().danger
            } else {
                cx.theme().muted_foreground
            },
            failed,
            None,
            filtered.map(|n| message("Filtered photos: {}", &[&number(n)])),
            StudioRoute::Workspace(Workspace::Issues),
        ),
        (
            "dashboard-metric-albums",
            tr("Albums"),
            IconName::FolderOpen,
            cx.theme().muted_foreground,
            albums,
            None,
            summary.map(|s| source_accounts(s.users_total)),
            StudioRoute::Workspace(Workspace::Albums),
        ),
    ];
    let cards = metrics.into_iter().enumerate().map(
        |(ix, (id, label, icon, color, value, badge, detail, route))| {
            let detail = detail.unwrap_or_default();
            let counts = value.map(|target| {
                (
                    target,
                    motion::animated_count((id, "count"), target, window, cx),
                )
            });
            let (title, value_row) = metric_display(label, counts, badge, &detail, placeholder, cx);
            let (icon, animate_icon) = HoverIcon::from(icon).bind(id, window, cx);
            let content = v_flex()
                .w_full()
                .min_w_0()
                .self_stretch()
                .whitespace_normal()
                .gap_1()
                .when(compact, Styled::gap_0p5)
                .child(metric_heading(label, icon, color, compact, cx))
                .child(value_row.when(compact, |row| row.min_h_9().gap_x_1()))
                .child(
                    div()
                        .min_h(rems(1.25))
                        .text_sm()
                        .when(compact, Styled::text_xs)
                        .text_color(muted_on_tint(cx))
                        .child(detail),
                );
            let mut sample = motion::SlideFadeSample::default();
            if summary.is_some() && !cx.reduce_motion() {
                sample = motion::stagger_enter(
                    ElementId::from((id, pane.hydrated_epoch)),
                    ix,
                    4,
                    motion::STAGGER_STEP_CARD,
                    point(Pixels::default(), window.rem_size() * 0.35),
                    motion::enter_transition(cx),
                    window,
                    cx,
                );
                sample.offset.y -= motion::transition(
                    (id, "lift"),
                    if pane.hovered_metric == Some(ix) {
                        window.rem_size() * motion::HOVER_LIFT_REM
                    } else {
                        Pixels::default()
                    },
                    motion::fast_enter_transition(cx),
                    window,
                    cx,
                );
            }
            let card = route_control(&entity, id.into(), title, route, cx)
                .when(summary.is_some() && !cx.reduce_motion(), |card| {
                    card.on_hover(cx.listener(move |pane, inside: &bool, window, cx| {
                        animate_icon(inside, window, cx);
                        if *inside || pane.hovered_metric == Some(ix) {
                            pane.hovered_metric = inside.then_some(ix);
                            cx.notify();
                        }
                    }))
                })
                .debug_selector(move || format!("dashboard-metric-{ix}"))
                .flex_1()
                .min_w(rems(11.))
                .p_4()
                .when(compact, |card| card.px_2().py_1p5())
                .rounded_lg()
                .bg(card_surface(cx))
                .border_1()
                .border_color(cx.theme().border)
                .opacity(sample.opacity)
                .child(content);
            MotionOffset::new(card, sample.offset)
        },
    );
    div()
        .flex()
        .flex_wrap()
        .items_stretch()
        .gap_4()
        .children(cards)
}

pub(super) fn daily_rate(rate: f64) -> String {
    // Round before grouping so a carry into the next thousand is preserved.
    let tenths = (rate.max(0.) * 10.).round() as i64;
    format!("{}.{}", number(tenths / 10), tenths % 10)
}

fn source_accounts(count: i64) -> String {
    let key = if count == 1 {
        "{} source account"
    } else {
        "{} source accounts"
    };
    message(key, &[&number(count)])
}

fn metric_heading(
    label: &'static str,
    icon: Icon,
    color: gpui::Hsla,
    compact: bool,
    cx: &App,
) -> Div {
    h_flex()
        .gap_2()
        .when(compact, Styled::gap_1)
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(
            h_flex()
                .flex_none()
                .size_6()
                .when(compact, Styled::size_5)
                .justify_center()
                .rounded_md()
                .bg(color.opacity(0.14))
                .child(icon.size_4().text_color(color)),
        )
        .child(div().flex_1().min_w_0().child(label))
        .child(
            Icon::new(IconName::ChevronRight)
                .size_4()
                .text_color(cx.theme().muted_foreground),
        )
}

fn metric_display(
    label: &str,
    counts: Option<(i64, i64)>,
    badge: Option<String>,
    detail: &str,
    placeholder: Option<gpui::Hsla>,
    cx: &App,
) -> (String, Div) {
    if let Some(fill) = placeholder.filter(|_| counts.is_none()) {
        return (
            format!("{label}. {}", tr("Checking Studio status…")),
            h_flex()
                .h_10()
                .child(div().w_20().h_5().rounded_md().bg(fill)),
        );
    }
    // Never announce transient digits as the new library count.
    let (target, visible) = counts.map_or_else(
        || ("—".into(), "—".into()),
        |(target, visible)| (number(target), number(visible)),
    );
    let mut title = format!("{label}: {target}.");
    for part in badge.as_deref().into_iter().chain([detail]) {
        if !part.is_empty() {
            title.push(' ');
            title.push_str(part);
        }
    }
    (title, metric_value(visible, badge, cx))
}

fn metric_value(value: String, badge: Option<String>, cx: &App) -> Div {
    h_flex()
        .items_baseline()
        .min_h_10()
        .flex_wrap()
        .gap_x_3()
        .child(display_number(value, cx))
        .when_some(badge, |row, text| {
            row.child(numeric_font_in(
                div()
                    .flex_1()
                    .min_w(rems(5.))
                    .text_sm()
                    .text_color(muted_on_tint(cx))
                    .child(text),
                cx,
            ))
        })
}

fn display_number(value: String, cx: &App) -> Div {
    numeric_font_in(div(), cx)
        .text_3xl()
        .line_height(gpui::relative(1.2))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(value)
}

fn library_total(total: i64, compact: bool, cx: &App) -> Stateful<Div> {
    let label = tr("Total photos");
    let value = number(total);
    div()
        .id("dashboard-library-total")
        .role(Role::Group)
        .aria_label(format!("{label}: {value}"))
        .flex()
        .when_else(
            compact,
            |line| line.items_baseline().gap_2(),
            |line| {
                line.flex_col()
                    .flex_grow_1()
                    .justify_center()
                    .min_h(rems(5.))
            },
        )
        .child(display_number(value, cx).when(compact, Styled::text_xl))
        .child(div().text_sm().text_color(muted_on_tint(cx)).child(label))
}

pub(super) fn count(summary: &OverviewSummary, key: &str) -> i64 {
    summary.photos_by_status.get(key).copied().unwrap_or(0)
}

fn status_color(key: &str, cx: &App) -> gpui::Hsla {
    match key {
        "uploaded" => cx.theme().blue,
        "pending" => cx.theme().warning,
        "failed" => cx.theme().danger,
        "no_face" => cx.theme().chart_2,
        "duplicate" => cx.theme().magenta,
        "multi_face" => cx.theme().cyan,
        "invalid_ratio" => cx.theme().yellow,
        "gif" => cx.theme().green,
        _ => cx.theme().muted_foreground,
    }
}

fn status_label(key: &str) -> &str {
    PHOTO_STATUSES
        .iter()
        .find(|(id, _)| *id == key)
        .map_or(key, |(_, label)| tr(label))
}

fn status_share(count: i64, total: i64) -> String {
    let percent = 100.0 * count as f64 / total.max(1) as f64;
    if count > 0 && percent < 0.1 {
        "<0.1%".to_owned()
    } else {
        format!("{percent:.1}%")
    }
}

pub(super) fn photo_status(
    summary: Option<&OverviewSummary>,
    loading: bool,
    placeholder: gpui::Hsla,
    compact: bool,
    entity: &Entity<DashboardPane>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let widget = dashboard_panel("dashboard-photo-status", compact, cx);
    let title = section_title(tr("Photo status")).debug_selector(|| "photo-status-heading".into());
    let Some(summary) = summary else {
        let widget = widget.child(title);
        if loading {
            return widget.child(photo_status_placeholder(placeholder));
        }
        return widget.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("No status data yet.")),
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
    // Native leave can retain the last hit coordinates. Disable the plot hitbox
    // and forget legend hover, not the chart itself. Tests send moves without native enter.
    let hover = (window.is_window_hovered() || cx.is_test())
        .then(|| window.use_keyed_state("photo-status-hover", cx, |_, _| StatusHover::default()));
    let hovered = hover.as_ref().map(|state| state.read(cx));
    let legend = hovered
        .and_then(|state| state.legend.as_deref())
        .filter(|key| count(summary, key) > 0);
    // Kit skips zero values but keeps each original index for linked legend hover.
    let slices = rows.iter().map(|(key, n)| {
        let color = status_color(key, cx);
        StatusSlice {
            count: *n,
            name: SharedString::from(status_label(key).to_owned()),
            color: match legend {
                Some(active) if active == *key => color.blend(cx.theme().foreground.opacity(0.18)),
                Some(_) => color.opacity(0.5),
                None => color,
            },
        }
    });
    widget
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                // Split surplus height with the legend without increasing either minimum.
                .when(total > 0, |header| header.flex_grow(0.6))
                .child(
                    v_flex()
                        .self_stretch()
                        .flex_none()
                        .when(!compact, Styled::gap_2)
                        .child(title)
                        .child(library_total(total, compact, cx)),
                )
                .when(total > 0, |ring| {
                    ring.child(
                        div()
                            .debug_selector(|| "photo-status-ring".into())
                            .self_stretch()
                            .flex_1()
                            .min_w_12()
                            .min_h_12()
                            .child(StatusRing::new(slices, total, hover.clone())),
                    )
                }),
        )
        .child(
            v_flex()
                .flex_grow_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .pt_1()
                .children(rows.into_iter().enumerate().map(|(ix, (key, count))| {
                    let share = status_share(count, total);
                    let status = status_label(key);
                    let formatted = number(count);
                    let id = SharedString::from(format!("photo-status-{key}"));
                    let (chevron, animate_icon) =
                        HoverIcon::from(IconName::ChevronRight).bind(id.clone(), window, cx);
                    route_control(
                        entity,
                        id,
                        format!("{status}: {formatted} ({share})"),
                        StudioRoute::PhotosStatus(key.into()),
                        cx,
                    )
                    .debug_selector(|| format!("photo-status-{key}"))
                    .when_some(hover.as_ref().filter(|_| count > 0), |row, hover| {
                        let hover = hover.clone();
                        let key = SharedString::from(key.to_owned());
                        row.when(hovered.and_then(|state| state.slice) == Some(ix), |row| {
                            row.bg(card_hover_surface(cx))
                        })
                        .on_hover(move |inside, window, cx| {
                            animate_icon(inside, window, cx);
                            hover.update(cx, |hover, cx| {
                                if *inside || hover.legend.as_ref() == Some(&key) {
                                    hover.legend = inside.then(|| key.clone());
                                    cx.notify();
                                }
                            });
                        })
                    })
                    .flex_grow_1()
                    .px_1p5()
                    .min_h_7()
                    .max_h(rems(3.))
                    .when(compact, |row| row.small().min_h_6().px_1())
                    .rounded_md()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .text_sm()
                    .child(
                        div()
                            .flex_none()
                            .size_2()
                            .rounded_full()
                            .bg(status_color(key, cx))
                            .when(count == 0, |dot| dot.opacity(0.35)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(status.to_owned()),
                    )
                    .child(
                        numeric_font_in(div(), cx)
                            .flex_none()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(formatted),
                    )
                    .child(numeric_font_in(
                        div()
                            .debug_selector(|| format!("photo-status-share-{key}"))
                            .flex_none()
                            .text_right()
                            .w_16()
                            .when(compact, |share| share.w(gpui::rems(3.5)))
                            .text_color(muted_on_tint(cx))
                            .child(share),
                        cx,
                    ))
                    .child(chevron.size_3().text_color(cx.theme().muted_foreground))
                })),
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
            h_flex()
                .h_20()
                .justify_between()
                .child(div().w_20().h_5().rounded_md().bg(fill))
                .child(div().size_16().rounded_full().border_4().border_color(fill)),
        )
        .child(v_flex().children((0..3).map(|_| {
            h_flex()
                .w_full()
                .h_7()
                .px_1()
                .child(div().w_20().h_2().rounded_md().bg(fill))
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
    range: impl std::hash::Hash,
    peak: i64,
    cx: &App,
) -> BarChart<UploadBucket, String, f64> {
    let color = cx.theme().blue;
    BarChart::new(buckets.iter().cloned())
        .id("dashboard-upload-bar-chart")
        .appear(true)
        .appear_key(range)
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

fn render_uploads(
    buckets: &[UploadBucket],
    range: impl std::hash::Hash,
    height: Pixels,
    cx: &App,
) -> gpui::AnyElement {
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
            .min_h(height)
            .max_h(CHART_PLOT_HEIGHT)
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(recessed_well_surface(cx))
            .p_6()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(reason)
            .into_any_element();
    }
    div()
        .debug_selector(|| "dashboard-upload-plot".to_owned())
        .w_full()
        .h(height)
        .flex_grow_1()
        .max_h(CHART_PLOT_HEIGHT)
        .child(upload_chart(buckets, range, peak, cx))
        .into_any_element()
}
