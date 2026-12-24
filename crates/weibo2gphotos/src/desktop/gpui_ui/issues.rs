//! Retry and failure triage plus recent sync history. Recovery itself stays in Photos.

use crate::desktop::gpui_ui::locale::{message, tr};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use chrono::Local;
use gpui::{App, Div, Entity, IntoElement, Render, Role, Task, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Icon, IconName,
    alert::Alert,
    button::{Button, ButtonVariants},
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
    group_box::{GroupBox, GroupBoxVariants},
    h_flex,
    scroll::ScrollableElement,
    skeleton::Skeleton,
    tag::Tag,
    v_flex,
};
use w2g_core::{datetime::parse_stored_datetime, models::RunStatus};
use w2g_db::queries::overview::RECENT_RUNS_LIMIT;
use w2g_db::{DbError, FailureClass, FailuresPayload, ReadOnlyDb, SyncRunRecord};

use super::{
    StudioRoute, Workspace,
    theme::{FontRole, Tone, paint_scope, tone, with_role_font},
};
use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::types::{ActiveJobDto, AppStateDto, JobKind};

const REFRESH_DURING_JOB: Duration = Duration::from_secs(5);
const PREVIEW_CHARS: usize = 120;

#[derive(Default)]
struct IssuesReport {
    failures: Option<FailuresPayload>,
    runs: Vec<SyncRunRecord>,
}

impl IssuesReport {
    fn read(path: &Path) -> Result<Self, DbError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let library = ReadOnlyDb::open_for(path, "studio issues")?;
        Ok(Self {
            failures: Some(library.query_failures()?),
            runs: library.get_recent_runs(RECENT_RUNS_LIMIT)?,
        })
    }
}

pub(super) struct IssuesPane {
    runtime: DesktopRuntime,
    app: Option<AppStateDto>,
    loaded_version: Option<String>,
    last_read: Option<Instant>,
    report: Option<IssuesReport>,
    error: Option<String>,
    retry_result: Option<Result<(), String>>,
    task: Option<Task<()>>,
    pending: bool,
    expanded_groups: HashSet<String>,
    expanded_errors: HashSet<i64>,
    triage_scroll: gpui::ScrollHandle,
    history_scroll: gpui::ScrollHandle,
}

impl gpui::EventEmitter<StudioRoute> for IssuesPane {}

impl IssuesPane {
    pub(super) fn new(runtime: DesktopRuntime, _: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let mut pane = Self {
            runtime,
            app: None,
            loaded_version: None,
            last_read: None,
            report: None,
            error: None,
            retry_result: None,
            task: None,
            pending: false,
            expanded_groups: HashSet::new(),
            expanded_errors: HashSet::new(),
            triage_scroll: gpui::ScrollHandle::new(),
            history_scroll: gpui::ScrollHandle::new(),
        };
        pane.refresh(cx);
        pane
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.task.is_some() {
            self.pending = true;
            return;
        }
        let runtime = self.runtime.clone();
        let loaded_version = self.loaded_version.clone();
        let last_outcome = self
            .app
            .as_ref()
            .and_then(|app| app.last_outcome.as_ref())
            .map(|out| out.id);
        let interval_elapsed = self
            .last_read
            .is_none_or(|read| read.elapsed() >= REFRESH_DURING_JOB);
        let task = cx.background_spawn(async move {
            let app = runtime.app_state_sync();
            let finished = app
                .last_outcome
                .as_ref()
                .is_some_and(|out| Some(out.id) != last_outcome);
            let running = app.active_job.is_some() || app.maintenance_job.is_some();
            let changed = loaded_version.as_deref() != Some(app.db_version.as_str());
            let report = (finished || (changed && (!running || interval_elapsed)))
                .then(|| IssuesReport::read(runtime.db_path()));
            (app, report)
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let (app, report) = task.await;
            let _ = this.update(cx, |pane, cx| pane.update_report(app, report, cx));
        }));
    }

    fn update_report(
        &mut self,
        app: AppStateDto,
        report: Option<Result<IssuesReport, DbError>>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(report) = report {
            self.loaded_version = Some(app.db_version.clone());
            self.last_read = Some(Instant::now());
            match report {
                Ok(report) => {
                    self.expanded_errors
                        .retain(|id| report.runs.iter().any(|run| run.run_id == *id));
                    self.report = Some(report);
                    self.error = None;
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        self.app = Some(app);
        self.task = None;
        if std::mem::take(&mut self.pending) {
            self.refresh(cx);
        }
        cx.notify();
    }

    fn failure_groups(&self, entity: &Entity<Self>, cx: &App) -> GroupBox {
        let mut column = GroupBox::new()
            .fill()
            .id("issues-failure-groups")
            .min_w_0()
            .w_full()
            .title(section_heading(tr("Photos needing attention")));
        let Some(failures) = self
            .report
            .as_ref()
            .and_then(|report| report.failures.as_ref())
        else {
            return if self.report.is_some() {
                column.child(empty_state(
                    tr("No retrying or failed photos"),
                    tr("Any problems found during sync will show here."),
                ))
            } else if self.error.is_some() {
                column.child(empty_state(
                    tr("Photo issues are unavailable"),
                    tr("Use Retry to read the library again."),
                ))
            } else {
                column.child(report_placeholder(
                    "issues-failures-loading",
                    tr("Checking for issues…"),
                    false,
                    cx,
                ))
            };
        };
        if failures.classes.is_empty() {
            return column.child(empty_state(
                tr("No retrying or failed photos"),
                tr("Any problems found during sync will show here."),
            ));
        }
        column = column
            .child(note(tr(
                "Open a group for source errors and photo examples.",
            )))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    // Use Kit's neutral foreground in both themes; text names each state.
                    .child(
                        Tag::secondary().child(message("{} retrying", &[&failures.retrying_total])),
                    )
                    .child(Tag::secondary().child(message("{} failed", &[&failures.dead_total])))
                    .when(failures.truncated, |row| {
                        row.child(note(tr("Showing a sample")))
                    }),
            );
        column.children(
            failures
                .classes
                .iter()
                .map(|group| self.failure_group(group, entity, cx)),
        )
    }

    fn failure_group(
        &self,
        group: &FailureClass,
        entity: &Entity<Self>,
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let counts = message("{} retrying · {} failed", &[&group.retrying, &group.dead]);
        let label = format!("{} · {counts}", group.class);
        let open = self.expanded_groups.contains(&group.class);
        let group_key = group.class.clone();
        let selector = format!("issue-group-{group_key}");
        let on_toggle = entity.clone();
        let category = div()
            .min_w_0()
            .flex_1()
            .text_sm()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(group.class.clone());
        let category = if open {
            category.whitespace_normal()
        } else {
            category.truncate()
        };
        let mut row = v_flex()
            .id(format!("issue-category-{}", group.class))
            .gap_1()
            .child(
                Button::new(selector.clone())
                    .ghost()
                    .aria_expanded(open)
                    .accessibility_label(label)
                    .w_full()
                    .child(disclosure(open))
                    .child(category)
                    .child(note(counts).flex_none().whitespace_nowrap())
                    .debug_selector(move || selector)
                    .on_click(move |_, _, cx| {
                        on_toggle.update(cx, |pane, cx| {
                            toggle(&mut pane.expanded_groups, group_key.clone());
                            cx.notify();
                        });
                    }),
            );
        if open {
            row = row.child(
                GroupBox::new()
                    .fill()
                    .id("failure-photo-examples")
                    .title(tr("Photo examples"))
                    .children(
                        group
                            .examples
                            .iter()
                            .map(|photo| Self::photo_example(photo, entity, cx)),
                    )
                    .when(group.examples.is_empty(), |detail| {
                        detail.child(note(tr("No photo examples in this group.")))
                    }),
            );
        }
        row
    }

    fn retry_button(photo: &w2g_db::FailureExample, entity: &Entity<Self>) -> Button {
        let target = photo.clone();
        let entity = entity.clone();
        let selector = format!("retry-failed-{}-{}", photo.uid, photo.pid);
        let question = message(
            "Queue failed photo {} from Weibo UID {} for the next sync?",
            &[&target.pid, &target.uid],
        );
        Button::new(selector.clone())
            .outline()
            .label(tr("Retry…"))
            .accessibility_label(question.clone())
            .debug_selector(move || selector)
            .on_click(move |_, window, cx| {
                let answer = window.prompt(
                    gpui::PromptLevel::Warning,
                    &question,
                    Some(tr(
                        "Only this photo will return to Pending. A future sync can upload it.",
                    )),
                    &[
                        gpui::PromptButton::cancel(tr("Cancel")),
                        gpui::PromptButton::new(tr("Queue retry")),
                    ],
                    cx,
                );
                let target = target.clone();
                entity.update(cx, |pane, cx| {
                    let runtime = pane.runtime.clone();
                    cx.spawn(async move |this, cx| {
                        if !matches!(answer.await, Ok(1)) {
                            return;
                        }
                        let result = cx
                            .background_spawn(async move { runtime.retry_failed_sync(&target) })
                            .await;
                        let _ = this.update(cx, |pane, cx| {
                            pane.retry_result = Some(result);
                            pane.loaded_version = None;
                            pane.refresh(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                });
            })
    }

    fn photo_example(photo: &w2g_db::FailureExample, entity: &Entity<Self>, cx: &App) -> Div {
        let filename = photo.filename.as_deref().unwrap_or(&photo.pid);
        let attempts = message(
            if photo.attempts == 1 {
                "{} attempt"
            } else {
                "{} attempts"
            },
            &[&photo.attempts],
        );
        let stamp = local_db_stamp(&photo.updated_at);
        let metadata = if stamp.trim().is_empty() {
            attempts
        } else {
            format!("{attempts} · {stamp}")
        };
        let accessible_name = message("Open photo: {} · {}", &[&filename, &metadata]);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(filename.to_owned()),
            )
            .child(note(metadata))
            .children(photo.last_error.as_ref().map(|error| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .child(note(tr("Source error")))
                    .child(
                        div()
                            .text_sm()
                            .whitespace_normal()
                            .text_color(cx.theme().foreground)
                            .child(error.clone()),
                    )
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        route_button(
                            entity,
                            format!("issue-photo-{}-{}", photo.uid, photo.pid),
                            tr("Open photo").to_owned(),
                            failure_example_route(photo),
                        )
                        .accessibility_label(accessible_name),
                    )
                    .when(photo.status == "failed", |row| {
                        row.child(Self::retry_button(photo, entity))
                    }),
            )
    }

    fn sync_history(&self, wide: bool, entity: &Entity<Self>, cx: &App) -> gpui::Stateful<Div> {
        let open_history = {
            let entity = entity.clone();
            Button::new("issues-open-history")
                .ghost()
                .icon(IconName::ChevronRight)
                .label(tr("View all history"))
                .on_click(move |_, _, cx| {
                    entity.update(cx, |_, cx| {
                        cx.emit(StudioRoute::Workspace(Workspace::History));
                    });
                })
        };
        let title = h_flex()
            .justify_between()
            .text_color(cx.theme().muted_foreground)
            .line_height(gpui::relative(1.25))
            .child(section_heading(tr("Sync history")))
            .child(open_history);
        let mut surface = v_flex()
            .w_full()
            .bg(cx.theme().group_box)
            .text_color(cx.theme().group_box_foreground)
            .p_4()
            .gap_3()
            .rounded(cx.theme().radius)
            .when(wide, |box_| box_.flex_1().min_h_0());
        surface = match &self.report {
            None if self.error.is_some() => surface.child(empty_state(
                tr("Sync history is unavailable"),
                tr("Use Retry to read the library again."),
            )),
            None => surface.child(report_placeholder(
                "issues-history-loading",
                tr("Loading sync history…"),
                true,
                cx,
            )),
            Some(report) if report.runs.is_empty() => surface.child(empty_state(
                tr("No sync history yet"),
                tr("Completed and interrupted runs will appear here."),
            )),
            Some(report) => {
                let rows = v_flex()
                    .w_full()
                    .gap_3()
                    .when(wide, Styled::pr_3)
                    .children(report.runs.iter().map(|run| self.run_row(run, entity, cx)));
                let list = if wide {
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .id("issues-sync-history-scroll")
                                .debug_selector(|| "issues-sync-history-scroll".to_owned())
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.history_scroll)
                                .child(rows),
                        )
                        .vertical_scrollbar(&self.history_scroll)
                } else {
                    rows
                };
                surface
                    .child(note(message("Last {} runs", &[&report.runs.len()])).flex_none())
                    .child(list)
            }
        };
        v_flex()
            .id("issues-sync-history")
            .debug_selector(|| "issues-sync-history".to_owned())
            .gap_3()
            .min_w_0()
            .when_else(
                wide,
                |col| col.flex_1().min_w(px(305.)).h_full().min_h_0(),
                Styled::w_full,
            )
            .child(title)
            .child(surface)
    }

    fn status_banners(&self, entity: &Entity<Self>) -> Vec<gpui::AnyElement> {
        let mut banners = Vec::new();
        if let Some(result) = &self.retry_result {
            let text = match result {
                Ok(()) => tr("Photo queued for the next sync.").to_owned(),
                Err(message) => message.clone(),
            };
            banners.push(
                div()
                    .id("retry-result")
                    .role(Role::Status)
                    .child(text)
                    .into_any_element(),
            );
        }
        if let Some(app) = &self.app {
            if let Some(job) = app
                .active_job
                .as_ref()
                .filter(|job| job.kind == JobKind::Sync)
            {
                banners.push(live_sync(job).into_any_element());
            }
            if let Some(config_error) = &app.config_error {
                banners.push(
                    Alert::warning("issues-config-warning", config_error.clone())
                        .title(tr("Configuration parse warning"))
                        .into_any_element(),
                );
            }
            if !app.db_exists {
                banners.push(
                    Alert::info(
                        "issues-new-library",
                        tr("Add an album and run a sync to start tracking issues."),
                    )
                    .title(tr("New workspace"))
                    .into_any_element(),
                );
            }
        }
        if let Some(error) = &self.error {
            let retry = entity.clone();
            banners.push(
                v_flex()
                    .gap_2()
                    .child(
                        Alert::error("issues-read-error", error.clone())
                            .title(tr("Could not load issues")),
                    )
                    .when(self.report.is_some(), |layout| {
                        layout.child(note(tr("Showing the last available results.")))
                    })
                    .child(
                        h_flex().child(
                            Button::new("issue-retry-read")
                                .secondary()
                                .label(tr("Retry"))
                                .on_click(move |_, _, cx| {
                                    retry.update(cx, |pane, cx| {
                                        pane.loaded_version = None;
                                        pane.last_read = None;
                                        pane.refresh(cx);
                                    });
                                }),
                        ),
                    )
                    .into_any_element(),
            );
        }
        banners
    }

    fn run_row(&self, run: &SyncRunRecord, entity: &Entity<Self>, cx: &App) -> gpui::Stateful<Div> {
        let id = run.run_id;
        let status = run
            .status
            .map_or(tr("No completion recorded"), RunStatus::as_str);
        let started = local_db_stamp(&run.started_at);
        let time = match run.duration_sec {
            Some(seconds) => format!("{started} · {seconds:.1}s"),
            None => started,
        };
        let color = match run.status {
            Some(RunStatus::Completed) => tone(Tone::Success),
            Some(RunStatus::Failed) => tone(Tone::Danger),
            _ => tone(Tone::Warning),
        };
        let mut row = with_role_font(v_flex(), FontRole::Data)
            .id(format!("issues-run-{id}"))
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(move || format!("run-title-{id}"))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(gpui::text!(message("Run #{}", &[&id]))),
                    )
                    .children(
                        run.mode
                            .as_ref()
                            .map(|mode| note(mode.clone()).text_color(cx.theme().muted_foreground)),
                    )
                    .child(div().flex_1())
                    .child(note(gpui::text!(status)).text_color(color)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(note(gpui::text!(message(
                        "{} uploaded · {} filtered · {} errors",
                        &[
                            &super::number(run.photos_uploaded),
                            &super::number(run.photos_rejected),
                            &super::number(run.photos_failed)
                        ]
                    ))))
                    .child(div().flex_1())
                    .child(note(time).text_color(cx.theme().muted_foreground)),
            );
        if let Some(error) = &run.error_message {
            let open = self.expanded_errors.contains(&id);
            let entity = entity.clone();
            row = row
                .child(
                    h_flex().child(
                        Button::new(format!("run-error-{id}"))
                            .ghost()
                            .aria_expanded(open)
                            .label(if open {
                                tr("Hide error details")
                            } else {
                                tr("Show error details")
                            })
                            .icon(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .debug_selector(move || format!("run-error-{id}"))
                            .on_click(move |_, _, cx| {
                                entity.update(cx, |pane, cx| {
                                    toggle(&mut pane.expanded_errors, id);
                                    cx.notify();
                                });
                            }),
                    ),
                )
                .child(
                    div()
                        .id(format!("run-error-description-{id}"))
                        .debug_selector(move || format!("run-error-description-{id}"))
                        .min_w_0()
                        .whitespace_normal()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(error_preview(error, open)),
                );
        }
        row
    }
}

impl Render for IssuesPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let viewport = super::content_viewport(window);
        let wide = viewport.width >= px(960.) && viewport.height >= px(660.);
        let actions = [
            (tr("Pending photos"), "pending"),
            (tr("Failed photos"), "failed"),
            (tr("Review duplicates"), "duplicate"),
            (tr("Open trash"), "trashed"),
        ];
        let shortcuts = GroupBox::new()
            .fill()
            .id("issues-open-in-photos")
            .min_w_0()
            .w_full()
            .title(section_heading(tr("Open in Photos")))
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_2()
                    .children(actions.into_iter().map(|(label, status)| {
                        route_button(
                            &entity,
                            format!("issue-filter-{status}"),
                            label.to_owned(),
                            StudioRoute::PhotosStatus(status.into()),
                        )
                        .outline()
                        .w_full()
                        .child(Icon::new(IconName::ChevronRight).size_4())
                    })),
            );
        let banners = self.status_banners(&entity);
        let triage = v_flex()
            .w_full()
            .min_w_0()
            .gap_4()
            .child(shortcuts)
            .child(self.failure_groups(&entity, cx));
        if wide {
            let left = div()
                .relative()
                .w(gpui::relative(0.36))
                .min_w(px(350.))
                .h_full()
                .min_h_0()
                .flex_none()
                .child(
                    div()
                        .id("issues-triage-scroll")
                        .debug_selector(|| "issues-triage-scroll".to_owned())
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.triage_scroll)
                        .child(triage),
                )
                .vertical_scrollbar(&self.triage_scroll);
            return v_flex()
                .id("issues-scroll")
                .size_full()
                .min_h_0()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .gap_4()
                .px_5()
                .pt_1()
                .pb_5()
                .children(
                    banners
                        .into_iter()
                        .map(|banner| div().flex_none().child(banner)),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .gap_4()
                        .child(left)
                        .child(self.sync_history(true, &entity, cx)),
                )
                .into_any_element();
        }
        let content = v_flex()
            .gap_4()
            .px_5()
            .pt_1()
            .pb_5()
            .children(banners)
            .child(triage)
            .child(self.sync_history(false, &entity, cx));
        div()
            .id("issues-scroll")
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(content)
            .overflow_y_scrollbar()
            .into_any_element()
    }
}

fn section_heading(text: &'static str) -> gpui::Stateful<Div> {
    with_role_font(div(), FontRole::Headings)
        .id(text)
        .role(Role::Heading)
        .text_lg()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(gpui::text!(text))
}

fn report_placeholder(
    id: &'static str,
    label: &'static str,
    pulse: bool,
    cx: &App,
) -> gpui::Stateful<Div> {
    let row = || {
        div()
            .w_full()
            .h(px(30.))
            .rounded_md()
            .bg(cx.theme().skeleton)
    };
    let panel = v_flex()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Status)
        .aria_label(label)
        .w_full()
        .gap_2();
    // The two reports can load together. Only the history column pulses.
    let panel = if pulse {
        panel.child(Skeleton::new().h(px(30.)).rounded_md())
    } else {
        panel.child(row())
    };
    panel.child(row())
}

fn note(text: impl IntoElement) -> Div {
    div().text_sm().child(text)
}

fn empty_state(heading: &'static str, detail: &'static str) -> Empty {
    Empty::new().header(
        EmptyHeader::new()
            .title(EmptyTitle::new().child(heading))
            .description(EmptyDescription::new().child(detail)),
    )
}

fn disclosure(open: bool) -> Icon {
    Icon::new(if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    })
    .size(px(14.))
    .flex_none()
}

fn route_button(
    entity: &Entity<IssuesPane>,
    id: String,
    label: String,
    route: StudioRoute,
) -> Button {
    let entity = entity.clone();
    Button::new(id.clone())
        .secondary()
        .label(label)
        .debug_selector(move || id)
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| cx.emit(route.clone()));
        })
}

fn failure_example_route(photo: &w2g_db::FailureExample) -> StudioRoute {
    StudioRoute::OpenPhoto {
        uid: photo.uid.clone(),
        pid: photo.pid.clone(),
    }
}

fn toggle<T: Eq + std::hash::Hash>(set: &mut HashSet<T>, value: T) {
    if !set.remove(&value) {
        set.insert(value);
    }
}

fn live_sync(job: &ActiveJobDto) -> GroupBox {
    let phase = super::dashboard::job_phase(job);
    GroupBox::new()
        .fill()
        .id("issues-live-sync")
        .title(section_heading(if job.dry_run {
            tr("Sync preview")
        } else {
            tr("Current sync")
        }))
        .child(note(gpui::text!(message(
            "{} · {} filtered · {} errors",
            &[
                &phase,
                &job.progress.photos_rejected,
                &job.progress.photos_failed
            ]
        ))))
}

fn local_db_stamp(raw: &str) -> String {
    parse_stored_datetime(raw).map_or_else(
        || raw.to_owned(),
        |stamp| {
            stamp
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

fn error_preview(error: &str, open: bool) -> String {
    if open {
        return error.to_owned();
    }
    let mut chars = error.chars();
    let mut preview = chars.by_ref().take(PREVIEW_CHARS).collect::<String>();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_core::models::PhotoStatus;
    use w2g_db::{PhotoRecord, SyncDatabase};

    #[test]
    fn issues_reader_never_creates_a_database_and_returns_existing_run() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("issues.sqlite3");
        let missing = IssuesReport::read(&path).unwrap();
        assert!(missing.failures.is_none());
        assert!(!path.exists());

        let db = SyncDatabase::open(&path).unwrap();
        let id = db.runs.start_sync_run(Some("fixture")).unwrap();
        let mut failed = PhotoRecord::new("fixture-photo", "fixture-post", PhotoStatus::Failed);
        failed.last_error = Some("HTTP 503: Unavailable".into());
        db.photos
            .record_batch_sync("fixture-user", 1, &["fixture-post"], &[failed], None, &[])
            .unwrap();
        db.close();

        let report = IssuesReport::read(&path).unwrap();
        let failures = report.failures.unwrap();
        assert_eq!((failures.dead_total, failures.retrying_total), (1, 0));
        assert_eq!(failures.classes.first().unwrap().class, "http 503");
        let example = failures.classes.first().unwrap().examples.first().unwrap();
        assert!(matches!(
            failure_example_route(example),
            StudioRoute::OpenPhoto { uid, pid } if uid == "fixture-user" && pid == "fixture-photo"
        ));
        let first = report.runs.first().unwrap();
        assert_eq!(first.run_id, id);
        assert_eq!(first.mode.as_deref(), Some("fixture"));
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn issues_loaders_are_only_shown_before_a_report_or_an_error(cx: &mut gpui::TestAppContext) {
        use std::sync::Arc;
        use w2g_core::credentials::MemoryCredentialStore;

        let home = tempfile::tempdir().expect("create an offline Studio home");
        let db_path = home.path().join("state.sqlite3");
        let runtime = DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            home.path().join("config.toml"),
            db_path.clone(),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(|app| {
            gpui_component::init(app);
            app.set_reduce_motion(true);
        });
        let (pane, cx) = cx.add_window_view(|window, cx| IssuesPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(1364.), px(820.)));
        cx.run_until_parked();

        let render = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear(app);
            });
        };
        let loading = ["issues-failures-loading", "issues-history-loading"];
        pane.update(cx, |pane, cx| {
            pane.report = None;
            pane.task = Some(cx.spawn(async |_, _| std::future::pending().await));
            cx.notify();
        });
        render(cx);
        for selector in loading {
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
        }

        // A later refresh must leave the last report in place, including an empty one.
        pane.update(cx, |pane, cx| {
            pane.report = Some(IssuesReport::default());
            cx.notify();
        });
        render(cx);
        for selector in loading {
            assert!(cx.debug_bounds(selector).is_none(), "{selector}");
        }

        pane.update(cx, |pane, cx| {
            pane.report = None;
            pane.error = Some("offline fixture error".to_owned());
            cx.notify();
        });
        render(cx);
        for selector in loading {
            assert!(cx.debug_bounds(selector).is_none(), "{selector}");
        }
        assert!(!db_path.exists());
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn sync_history_keeps_saved_results_with_and_without_a_live_job(cx: &mut gpui::TestAppContext) {
        use std::sync::Arc;
        use w2g_core::credentials::MemoryCredentialStore;
        use w2g_db::{FinishSyncRunParams, UpdateSyncRunProgressParams};

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let path = home.join("issues.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let completed = db.runs.start_sync_run(None).unwrap();
        db.runs
            .finish_sync_run(&FinishSyncRunParams {
                photos_uploaded: 8,
                ..FinishSyncRunParams::completed(completed)
            })
            .unwrap();
        let run_id = db.runs.start_sync_run(None).unwrap();
        db.runs
            .update_sync_run_progress(&UpdateSyncRunProgressParams {
                run_id,
                photos_uploaded: 4,
                photos_rejected: 3,
                photos_failed: 2,
                ..Default::default()
            })
            .unwrap();
        db.close();

        let runtime = DesktopRuntime::with_credential_store(
            home.to_owned(),
            home.join("config.toml"),
            path,
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| IssuesPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(1364.), px(820.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();

        // Job IDs and SQLite run IDs can coincide even for unrelated work.
        let active = ActiveJobDto {
            id: u64::try_from(run_id).unwrap(),
            kind: JobKind::Sync,
            scope: None,
            started_at: String::new(),
            stop_requested: false,
            dry_run: false,
            progress: crate::desktop::types::JobProgressDto {
                phase: crate::desktop::types::JobPhase::Uploading,
                photos_rejected: 5,
                photos_failed: 9,
                ..Default::default()
            },
        };
        let preview = ActiveJobDto {
            dry_run: true,
            stop_requested: true,
            ..active.clone()
        };
        for (job, heading, phase) in [
            (None, None, None),
            (Some(active), Some("Current sync"), Some("uploading")),
            (Some(preview), Some("Sync preview"), Some("stopping")),
        ] {
            pane.update(cx, |pane, cx| {
                pane.app.as_mut().unwrap().active_job = job;
                cx.notify();
            });
            cx.run_until_parked();
            let text = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
            let tree: serde_json::Value = serde_json::from_str(&text).unwrap();
            let nodes = tree["nodes"].as_object().unwrap();
            let visible = |label: &str| nodes.values().any(|node| node["aria"]["value"] == label);
            assert!(visible(&format!("Run #{run_id}")));
            assert!(visible(&format!("Run #{completed}")));
            #[cfg(debug_assertions)]
            if heading.is_none() {
                assert_eq!((run_id, completed), (2, 1));
                let first = cx.debug_bounds("run-title-2").unwrap();
                let next = cx.debug_bounds("run-title-1").unwrap();
                assert!(next.top() >= first.bottom() && next.top() - first.top() <= px(100.));
            }
            assert!(visible("No completion recorded"));
            assert!(!visible("running"));
            assert!(visible("4 uploaded · 3 filtered · 2 errors"));
            assert!(visible("completed"));
            assert!(visible("8 uploaded · 0 filtered · 0 errors"));
            for label in ["Current sync", "Sync preview"] {
                assert_eq!(visible(label), heading == Some(label));
            }
            for stage in ["uploading", "stopping"] {
                assert_eq!(
                    visible(&format!("{stage} · 5 filtered · 9 errors")),
                    phase == Some(stage)
                );
            }
        }
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn sync_history_scrolls_locally_in_wide_layout_without_moving_triage(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        use w2g_core::credentials::MemoryCredentialStore;
        use w2g_db::FinishSyncRunParams;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let path = home.join("issues.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        for n in 1..=25 {
            let run_id = db.runs.start_sync_run(Some("fixture")).unwrap();
            db.runs
                .finish_sync_run(&FinishSyncRunParams {
                    photos_uploaded: n,
                    ..FinishSyncRunParams::completed(run_id)
                })
                .unwrap();
        }
        db.close();

        let runtime = DesktopRuntime::with_credential_store(
            home.to_owned(),
            home.join("config.toml"),
            path,
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| IssuesPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(1364.), px(820.)));
        cx.run_until_parked();

        let history_scroll = cx
            .debug_bounds("issues-sync-history-scroll")
            .expect("wide sync history local scroll viewport");
        let shortcuts_before = cx
            .debug_bounds("issue-filter-pending")
            .expect("left triage shortcut button");
        let top_run_before = cx.debug_bounds("run-title-25").expect("latest run title");
        assert!(
            history_scroll.bottom() <= px(820.),
            "history scroll {history_scroll:?} must stay bounded within the viewport"
        );
        let max_scroll = pane.read_with(cx, |pane, _| pane.history_scroll.max_offset().y);
        assert!(
            max_scroll > px(200.),
            "25 sync runs should overflow locally inside {history_scroll:?} (max_scroll={max_scroll:?})"
        );

        pane.update(cx, |pane, cx| {
            pane.history_scroll
                .set_offset(gpui::point(px(0.), px(-240.)));
            cx.notify();
        });
        cx.run_until_parked();

        assert_eq!(
            cx.debug_bounds("issue-filter-pending"),
            Some(shortcuts_before),
            "scrolling Sync history must not move left-column triage cards"
        );
        let top_run_after = cx.debug_bounds("run-title-25").expect("latest run title");
        assert!(
            top_run_after.origin.y < top_run_before.origin.y,
            "Sync history content should scroll inside its local container"
        );

        // At the 960x560 minimum size with active banners, fall back to stacked scrolling
        // so Sync history is never crushed to an unusable sliver.
        pane.update(cx, |pane, cx| {
            let app = pane.app.as_mut().expect("loaded app state");
            app.config_error = Some("Sample configuration warning".to_owned());
            app.active_job = Some(ActiveJobDto {
                id: 99,
                kind: JobKind::Sync,
                scope: None,
                started_at: String::new(),
                stop_requested: false,
                dry_run: false,
                progress: crate::desktop::types::JobProgressDto::default(),
            });
            pane.error = Some("Sample read error".to_owned());
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(960.), px(560.)));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("issues-sync-history-scroll").is_none(),
            "960x560 must use the outer stacked scroll instead of pinning banners above Sync history"
        );
        let history_panel = cx
            .debug_bounds("issues-sync-history")
            .expect("stacked Sync history panel");
        assert!(
            history_panel.size.height >= px(200.),
            "stacked Sync history panel should retain full readable height: {history_panel:?}"
        );
    }

    #[test]
    fn corrupt_file_surfaces_read_error_instead_of_empty_history() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("broken.sqlite3");
        std::fs::write(&path, "not SQLite").unwrap();
        assert!(IssuesReport::read(&path).is_err());
    }

    #[test]
    fn error_preview_keeps_unicode_and_expands_the_full_error() {
        let full = "Ả".repeat(PREVIEW_CHARS + 1);
        let preview = error_preview(&full, false);
        assert!(preview.ends_with('…'));
        assert_eq!(preview.chars().count(), PREVIEW_CHARS + 1);
        assert_eq!(error_preview(&full, true), full);
        assert_eq!(error_preview("Short error", false), "Short error");
    }
}
