//! Unified run history: sync runs from the audit log plus finished Studio jobs.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use gpui::{
    App, Context, Div, Entity, IntoElement, Render, Role, Task, Window, div, prelude::*, rems,
};
use gpui_component::{
    ActiveTheme, IconName, Selectable, Sizable,
    accordion::Accordion,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    scroll::ScrollableElement,
    skeleton::Skeleton,
    v_flex,
};
use w2g_core::datetime::{format_local_stored_stamp as local_db_stamp, parse_stored_datetime};
use w2g_core::logging::log_warn;
use w2g_core::models::RunStatus;
use w2g_db::{DbError, JobRunRecord, ReadOnlyDb, SyncRunRecord};

use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{JobKind, JobOutcomeKind, JobText};
use w2g_studio_core::{
    input::number,
    locale::{message, tr},
    motion,
    route::StudioRoute,
    theme::{
        card_hover_surface, empty_state as themed_empty_state, muted_on_tint, numeric_font_in,
        paint_scope, segmented_active_surface,
    },
};

const REFRESH_DURING_JOB: Duration = Duration::from_secs(5);
/// UI cap for the merged list; keep in step with `w2g_db::JOB_RUNS_RETENTION`.
const HISTORY_LIMIT: usize = 500;

#[derive(Default)]
struct HistoryReport {
    entries: Vec<HistoryEntry>,
}

/// Normalized row status; translated when the row is painted.
#[derive(Clone, Copy)]
enum HistoryStatus {
    /// Sync run without a recorded completion (in flight, or left by a crash).
    Unfinished,
    Completed,
    CompletedWithFailures,
    Failed,
    Interrupted,
    Job(JobOutcomeKind),
}

/// Row summary; sync counts stay typed so the template is translated at paint.
enum HistorySummary {
    Sync {
        uploaded: i64,
        rejected: i64,
        failed: i64,
    },
    Job(JobText),
    Text(String),
}

/// One row of the merged history, normalized for display.
struct HistoryEntry {
    key: String,
    kind: JobKind,
    mode: Option<String>,
    dry_run: bool,
    scope: Option<String>,
    status: HistoryStatus,
    summary: HistorySummary,
    counts: [Option<i64>; 5],
    started_at: String,
    duration: Option<String>,
    error: Option<String>,
}

const COUNT_KEYS: [&str; 5] = [
    "Processed: {}",
    "Skipped: {}",
    "Failed: {}",
    "Matched: {}",
    "Remaining: {}",
];

impl HistoryEntry {
    fn from_sync(run: &SyncRunRecord) -> Self {
        let status = match run.status {
            None => HistoryStatus::Unfinished,
            Some(RunStatus::Completed) if run.photos_failed > 0 => {
                HistoryStatus::CompletedWithFailures
            }
            Some(RunStatus::Completed) => HistoryStatus::Completed,
            Some(RunStatus::Failed) => HistoryStatus::Failed,
            Some(RunStatus::Interrupted) => HistoryStatus::Interrupted,
        };
        Self {
            key: format!("sync-{}", run.run_id),
            kind: JobKind::Sync,
            mode: run.mode.clone(),
            dry_run: false,
            scope: None,
            status,
            summary: HistorySummary::Sync {
                uploaded: run.photos_uploaded,
                rejected: run.photos_rejected,
                failed: run.photos_failed,
            },
            counts: [None; 5],
            started_at: run.started_at.clone(),
            duration: run.duration_sec.map(|seconds| format!("{seconds:.1}s")),
            error: run.error_message.clone(),
        }
    }

    fn from_job(run: &JobRunRecord) -> Option<Self> {
        let Some(kind) = JobKind::from_canonical(&run.kind) else {
            log_warn(
                "studio.history",
                Some("unknown_job_kind"),
                &[(
                    "kind",
                    w2g_core::logging::LogFieldValue::from(run.kind.as_str()),
                )],
                "Skipping a history row with an unknown job kind.",
            );
            return None;
        };
        let outcome = JobOutcomeKind::from_canonical(&run.outcome).unwrap_or(if run.ok {
            JobOutcomeKind::Completed
        } else if run.interrupted {
            JobOutcomeKind::Interrupted
        } else {
            JobOutcomeKind::Failed
        });
        Some(Self {
            key: format!("job-{}", run.job_run_id),
            kind,
            mode: None,
            dry_run: run.dry_run,
            scope: run.scope.clone(),
            status: HistoryStatus::Job(outcome),
            summary: serde_json::from_str(&run.summary).map_or_else(
                |_| HistorySummary::Text(run.summary.clone()),
                HistorySummary::Job,
            ),
            counts: [
                run.processed,
                run.skipped,
                run.failed,
                run.matched,
                run.remaining,
            ],
            started_at: run.started_at.clone(),
            duration: elapsed_seconds(&run.started_at, &run.finished_at)
                .map(|seconds| format!("{seconds}s")),
            error: run.error.clone(),
        })
    }

    fn sort_key(&self) -> i64 {
        parse_stored_datetime(&self.started_at)
            .map_or(0, w2g_core::datetime::ArchiveTimestamp::timestamp_millis)
    }

    fn summary_and_counts(&self) -> (Option<String>, Vec<String>) {
        let summary = match &self.summary {
            HistorySummary::Sync {
                uploaded,
                rejected,
                failed,
            } => {
                return (
                    None,
                    vec![
                        message("{} uploaded", &[&number(*uploaded)]),
                        message("{} filtered", &[&number(*rejected)]),
                        message(
                            if *failed == 1 {
                                "{} error"
                            } else {
                                "{} errors"
                            },
                            &[&number(*failed)],
                        ),
                    ],
                );
            }
            HistorySummary::Job(text) => text.render(|key| match key {
                // Older receipts only recorded found minus active uploads, not the individual reasons.
                "({} not uploaded, {} album-filtered, {} already archived)" => tr(
                    "({} without an active upload record, {} album-filtered, {} already archived)",
                ),
                _ => tr(key),
            }),
            HistorySummary::Text(text) => text.clone(),
        };
        // A matched count identifies a measured search result. Do not relabel a
        // generic maintenance error or infer missing counts in an older row.
        let mut keys = COUNT_KEYS;
        if self.kind == JobKind::SearchAndTrash && self.counts[3].is_some() {
            keys[0] = "Trashed: {}";
            keys[4] = "Not completed: {}";
        }
        let counts = self
            .counts
            .into_iter()
            .zip(keys)
            .filter_map(|(value, key)| value.map(|value| message(key, &[&number(value)])))
            .collect();
        (Some(summary), counts)
    }
}

fn presentation(status: HistoryStatus, cx: &App) -> (&'static str, gpui::Hsla) {
    match status {
        HistoryStatus::Unfinished => (tr("Unfinished"), cx.theme().warning),
        HistoryStatus::Completed => (tr("Completed"), cx.theme().success),
        HistoryStatus::CompletedWithFailures => {
            (tr("Completed with failed photos"), cx.theme().warning)
        }
        HistoryStatus::Failed => (tr("Failed"), cx.theme().danger),
        HistoryStatus::Interrupted => (tr("Interrupted"), cx.theme().warning),
        HistoryStatus::Job(kind) => crate::activity::outcome_presentation(kind, cx),
    }
}

/// Hide a summary that only repeats the error; raw diagnostics stay behind the
/// explicit disclosure control.
fn visible_summary<'a>(summary: &'a str, error: Option<&str>) -> Option<&'a str> {
    (!summary.is_empty() && error != Some(summary)).then_some(summary)
}

fn merge_entries(sync: &[SyncRunRecord], jobs: &[JobRunRecord]) -> Vec<HistoryEntry> {
    let mut entries = sync
        .iter()
        .map(HistoryEntry::from_sync)
        .chain(jobs.iter().filter_map(HistoryEntry::from_job))
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.sort_key()));
    entries.truncate(HISTORY_LIMIT);
    entries
}

/// Decide whether a refresh must re-read the database. A failed read leaves
/// the previous version cached, so the next refresh retries the same version.
fn should_reload(
    loaded_version: Option<&str>,
    current_version: &str,
    running: bool,
    interval_elapsed: bool,
) -> bool {
    loaded_version != Some(current_version) && (!running || interval_elapsed)
}

impl HistoryReport {
    fn read(path: &Path) -> Result<Self, DbError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let library = ReadOnlyDb::open_for(path, "studio history")?;
        Ok(Self {
            entries: merge_entries(
                &library.get_recent_runs(HISTORY_LIMIT)?,
                &library.get_recent_job_runs(HISTORY_LIMIT)?,
            ),
        })
    }
}

impl gpui::EventEmitter<StudioRoute> for HistoryPane {}

pub struct HistoryPane {
    runtime: DesktopRuntime,
    loaded_version: Option<String>,
    last_read: Option<Instant>,
    report: Option<HistoryReport>,
    entrance: crate::entrance::ListEntrance,
    running_key: Option<String>,
    error: Option<String>,
    task: Option<Task<()>>,
    pending: bool,
    filter: Option<JobKind>,
    expanded_errors: HashSet<String>,
}

impl std::fmt::Debug for HistoryPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryPane")
            .field("pending", &self.pending)
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

impl HistoryPane {
    pub fn new(runtime: DesktopRuntime, _: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let mut pane = Self {
            runtime,
            loaded_version: None,
            last_read: None,
            report: None,
            entrance: Default::default(),
            running_key: None,
            error: None,
            task: None,
            pending: false,
            filter: None,
            expanded_errors: HashSet::new(),
        };
        pane.refresh(cx);
        pane
    }

    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.task.is_some() {
            self.pending = true;
            return;
        }
        let runtime = self.runtime.clone();
        let loaded_version = self.loaded_version.clone();
        let interval_elapsed = self
            .last_read
            .is_none_or(|read| read.elapsed() >= REFRESH_DURING_JOB);
        let task = cx.background_spawn(async move {
            let app = runtime.app_state_sync();
            let running = app.active_job.is_some() || app.maintenance_job.is_some();
            let reload = should_reload(
                loaded_version.as_deref(),
                &app.db_version,
                running,
                interval_elapsed,
            );
            let report = reload.then(|| HistoryReport::read(runtime.db_path()));
            (app, report)
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let (app, report) = task.await;
            let _ = this.update(cx, |pane, cx| pane.update_report(&app, report, cx));
        }));
    }

    fn update_report(
        &mut self,
        app: &w2g_desktop::types::AppStateDto,
        report: Option<Result<HistoryReport, DbError>>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(report) = report {
            match report {
                Ok(report) => {
                    // Cache only success: a failed read must retry on the next
                    // refresh even while the database version is unchanged.
                    self.loaded_version = Some(app.db_version.clone());
                    self.last_read = Some(Instant::now());
                    let keys = report
                        .entries
                        .iter()
                        .map(|entry| entry.key.clone())
                        .collect::<HashSet<_>>();
                    self.expanded_errors.retain(|key| keys.contains(key));
                    if let Some(filter) = self.filter
                        && !report.entries.iter().any(|entry| entry.kind == filter)
                    {
                        self.filter = None;
                    }
                    self.entrance.loaded(report.entries.len());
                    self.report = Some(report);
                    self.error = None;
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        // Unfinished rows can outlive a crash. Only the worker's own row is live.
        self.running_key = app
            .activity_jobs()
            .find(|job| job.kind == JobKind::Sync)
            .and_then(|job| job.run_id)
            .and_then(|run_id| {
                let entries = &self.report.as_ref()?.entries;
                let expected_key = format!("sync-{run_id}");
                entries
                    .iter()
                    .any(|entry| {
                        entry.key == expected_key
                            && entry.kind == JobKind::Sync
                            && matches!(entry.status, HistoryStatus::Unfinished)
                    })
                    .then_some(expected_key)
            });
        self.task = None;
        if std::mem::take(&mut self.pending) {
            self.refresh(cx);
        }
        cx.notify();
    }

    fn entry_row(
        &self,
        entry: &HistoryEntry,
        entity: &Entity<Self>,
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let running = self.running_key.as_ref() == Some(&entry.key);
        let (status, color) = if running {
            (tr("Running"), cx.theme().info)
        } else {
            presentation(entry.status, cx)
        };
        let time = match &entry.duration {
            Some(duration) => format!("{} · {duration}", local_db_stamp(&entry.started_at)),
            None => local_db_stamp(&entry.started_at),
        };
        let (summary, counts) = entry.summary_and_counts();
        let mode = entry.mode.as_deref().and_then(|mode| {
            // Avoid repeating "Sync sync" for standard full sync runs.
            if entry.kind == JobKind::Sync && mode.eq_ignore_ascii_case("sync") {
                None
            } else {
                Some(mode.to_owned())
            }
        });
        let mut row = v_flex()
            .id(format!("history-run-{}", entry.key))
            .debug_selector({
                let key = entry.key.clone();
                move || format!("history-run-{key}")
            })
            .min_w_0()
            .gap_1p5()
            .py_4()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_3()
                    .gap_y_1()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr(entry.kind.display_label())),
                    )
                    .children(mode.map(|mode| note(mode).text_color(cx.theme().muted_foreground)))
                    .when(entry.dry_run, |row| {
                        row.child(note(tr("Dry run")).font_weight(gpui::FontWeight::SEMIBOLD))
                    })
                    .children(entry.scope.as_ref().map(|scope| {
                        note(scope.clone())
                            .min_w_0()
                            .text_color(cx.theme().muted_foreground)
                    }))
                    .child(
                        h_flex()
                            .id(format!("history-status-{}", entry.key))
                            .role(Role::Status)
                            .aria_label(status)
                            .min_w_0()
                            .text_sm()
                            .gap_1p5()
                            .when_else(
                                running && !cx.reduce_motion(),
                                |status| {
                                    status.child(motion::live_pulse_dot(
                                        format!("history-pulse-{}", entry.key),
                                        true,
                                        color,
                                        cx,
                                    ))
                                },
                                |status| {
                                    status
                                        .child(div().flex_none().size_2().rounded_full().bg(color))
                                },
                            )
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(status),
                    )
                    .child(numeric_font_in(
                        note(time)
                            .ml_auto()
                            .min_w_0()
                            .text_color(cx.theme().muted_foreground),
                        cx,
                    )),
            )
            .children(
                summary
                    .as_deref()
                    .and_then(|text| visible_summary(text, entry.error.as_deref()))
                    .map(|summary| {
                        numeric_font_in(
                            note(gpui::Text::new("summary".into(), summary.to_owned().into())),
                            cx,
                        )
                    }),
            );
        if !counts.is_empty() {
            // Keep each count together when wrapping, but announce one summary.
            let metrics = h_flex()
                .id(if summary.is_some() {
                    "counts"
                } else {
                    "summary"
                })
                .role(Role::Label)
                .aria_value(counts.join(" · "))
                .flex_wrap()
                .gap_x_4()
                .gap_y_1()
                .text_sm()
                .text_color(muted_on_tint(cx))
                .children(counts.into_iter().map(|label| div().min_w_0().child(label)));
            row = row.child(numeric_font_in(metrics, cx));
        }
        if let Some(error) = &entry.error {
            row = row.child(self.entry_error_section(&entry.key, error, entity, cx));
        }
        row
    }

    fn entry_error_section(
        &self,
        key: &str,
        error: &str,
        entity: &Entity<Self>,
        cx: &App,
    ) -> Accordion {
        let open = self.expanded_errors.contains(key);
        let label = if open {
            tr("Hide error details")
        } else {
            tr("Show error details")
        };
        let selector = format!("history-error-{key}");
        let title = div()
            .flex_1()
            .debug_selector(|| selector.clone())
            .child(label);
        let entity = entity.clone();
        let toggle_key = key.to_owned();
        Accordion::new(selector.clone())
            .bordered(false)
            .small()
            .h_auto()
            .flex_none()
            .item(|item| {
                item.open(open)
                    .title(title)
                    .accessibility_label(label)
                    .accessibility_id(selector)
                    .bg(cx.theme().transparent)
                    .hover(|style| style.bg(card_hover_surface(cx)))
                    .title_style(gpui::StyleRefinement::default().py_1().rounded_md())
                    .content_style(gpui::StyleRefinement::default().p_0().pt_1())
                    // Kit can keep a closing panel mounted. Never build a hidden diagnostic.
                    .when(open, |item| {
                        item.child(
                            div()
                                .debug_selector(|| format!("history-error-text-{key}"))
                                .min_w_0()
                                .whitespace_normal()
                                .text_sm()
                                .text_color(cx.theme().foreground)
                                .child(gpui::Text::new(
                                    "error-detail".into(),
                                    error.to_owned().into(),
                                )),
                        )
                    })
            })
            .on_toggle_click(move |indices, _, cx| {
                entity.update(cx, |pane, cx| {
                    if indices.is_empty() {
                        pane.expanded_errors.remove(&toggle_key);
                    } else {
                        pane.expanded_errors.insert(toggle_key.clone());
                    }
                    cx.notify();
                });
            })
    }

    fn filter_row(&self, entries: &[HistoryEntry], entity: &Entity<Self>, cx: &App) -> Option<Div> {
        let mut kinds = entries.iter().map(|entry| entry.kind).collect::<Vec<_>>();
        kinds.sort_by_key(|kind| kind.display_label());
        kinds.dedup_by_key(|kind| kind.as_str());
        if kinds.len() < 2 {
            return None;
        }
        let chip = |label: &'static str, value: Option<JobKind>, entity: &Entity<Self>| {
            let selected = self.filter == value;
            let entity = entity.clone();
            Button::new(format!(
                "history-filter-{}",
                value.map_or("all", JobKind::as_str)
            ))
            .label(label)
            .ghost()
            .selected(selected)
            .toggled(selected)
            .when(selected, |button| {
                button
                    .bg(segmented_active_surface(cx))
                    .text_color(cx.theme().foreground)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
            })
            .on_click(move |_, _, cx| {
                entity.update(cx, |pane, cx| {
                    pane.filter = value;
                    cx.notify();
                });
            })
        };
        Some(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(chip(tr("All"), None, entity))
                .children(
                    kinds
                        .into_iter()
                        .map(|kind| chip(tr(kind.display_label()), Some(kind), entity)),
                ),
        )
    }

    fn list(&self, entity: &Entity<Self>, cx: &App) -> Div {
        let surface = v_flex().w_full();
        match &self.report {
            None if self.error.is_some() => surface.child(themed_empty_state(
                IconName::TriangleAlert,
                tr("History is unavailable"),
                tr("Use Refresh in the toolbar to read the library again."),
                cx,
            )),
            None => surface.child(placeholder("history-loading", cx)),
            Some(report) if report.entries.is_empty() => surface.child(themed_empty_state(
                IconName::FileText,
                tr("No history yet"),
                tr("Completed syncs and Studio jobs will appear here."),
                cx,
            )),
            Some(report) => {
                let visible = report
                    .entries
                    .iter()
                    .filter(|entry| self.filter.is_none_or(|kind| entry.kind == kind));
                surface.children(
                    visible.enumerate().map(|(ix, entry)| {
                        self.entrance.row(ix, self.entry_row(entry, entity, cx))
                    }),
                )
            }
        }
    }
}

impl Render for HistoryPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        self.entrance.sample("history-row", window, cx);
        let entity = cx.entity();
        let filters = self
            .report
            .as_ref()
            .and_then(|report| self.filter_row(&report.entries, &entity, cx));
        let count = self.report.as_ref().map(|report| {
            report
                .entries
                .iter()
                .filter(|entry| self.filter.is_none_or(|kind| entry.kind == kind))
                .count()
        });
        let error = self
            .error
            .as_ref()
            .map(|error| Alert::error("history-error-banner", error.clone()).small());
        div()
            .id("history-page")
            .debug_selector(|| "history-page".into())
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .id("history-content")
                    .w_full()
                    .max_w(rems(68.))
                    .mx_auto()
                    .gap_4()
                    .px_5()
                    .pt_4()
                    .pb_5()
                    .child(
                        h_flex()
                            .justify_between()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .id("history-heading")
                                    .role(Role::Heading)
                                    .aria_label(tr("Run history"))
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(tr("Run history")),
                            )
                            .when_some(count.filter(|&n| n > 0), |row, n| {
                                row.child(numeric_font_in(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(if n == 1 {
                                            tr("1 run").to_owned()
                                        } else {
                                            message("Last {} runs", &[&n])
                                        }),
                                    cx,
                                ))
                            }),
                    )
                    .children(error)
                    .children(filters)
                    .child(self.list(&entity, cx)),
            )
            .into_any_element()
    }
}

fn placeholder(id: &'static str, cx: &App) -> gpui::Stateful<Div> {
    v_flex()
        .id(id)
        .role(Role::Status)
        .w_full()
        .gap_2()
        .child(Skeleton::new().h_8().rounded_md())
        .child(div().w_full().h_8().rounded_md().bg(cx.theme().skeleton))
}

fn note(text: impl IntoElement) -> Div {
    div().text_sm().child(text)
}

/// Whole seconds between two stored UTC stamps, if both parse.
fn elapsed_seconds(started: &str, finished: &str) -> Option<u64> {
    let start = parse_stored_datetime(started)?;
    let end = parse_stored_datetime(finished)?;
    let millis = end.duration_since(start).as_millis();
    u64::try_from(millis).ok().map(|millis| millis / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(feature = "gpui-ui-test", feature = "studio-demo", debug_assertions))]
    use gpui::px;

    fn sync_run(run_id: i64, started_at: &str) -> SyncRunRecord {
        SyncRunRecord {
            run_id,
            started_at: started_at.to_owned(),
            completed_at: None,
            duration_sec: None,
            mode: Some("watch".to_owned()),
            status: Some(RunStatus::Completed),
            batches_synced: 0,
            wall_pages: 0,
            photos_discovered: 0,
            photos_matched: 0,
            photos_uploaded: 1,
            photos_rejected: 0,
            photos_failed: 0,
            error_message: None,
        }
    }

    fn job_run(id: i64, kind: &str, started_at: &str) -> JobRunRecord {
        JobRunRecord {
            job_run_id: id,
            kind: kind.to_owned(),
            outcome: "completed".to_owned(),
            ok: true,
            interrupted: false,
            dry_run: false,
            started_at: started_at.to_owned(),
            finished_at: started_at.to_owned(),
            summary: "done".to_owned(),
            error: None,
            scope: None,
            phase: None,
            processed: None,
            skipped: None,
            failed: None,
            matched: None,
            remaining: None,
        }
    }

    #[test]
    fn history_elapsed_uses_real_instants_and_truncates_duration() {
        assert_eq!(
            elapsed_seconds("2024-11-03T01:30:00-04:00", "2024-11-03T01:30:00-05:00"),
            Some(3600)
        );
        assert_eq!(
            elapsed_seconds("2024-03-10T01:59:00-05:00", "2024-03-10T03:00:00-04:00"),
            Some(60)
        );
        assert_eq!(
            elapsed_seconds("1970-01-01T00:00:00.000000001Z", "1970-01-01T00:00:01Z"),
            Some(0)
        );
        assert_eq!(
            elapsed_seconds("1970-01-01T00:00:00.000000001Z", "1970-01-01T00:00:00Z"),
            Some(0)
        );
        assert_eq!(
            elapsed_seconds("1970-01-01T00:00:01Z", "1970-01-01T00:00:00Z"),
            None
        );
        assert_eq!(elapsed_seconds("malformed", "1970-01-01T00:00:00Z"), None);
    }

    #[test]
    fn merged_history_is_newest_first_and_skips_unknown_kinds() {
        let sync = vec![
            sync_run(1, "2026-12-23 10:00:00"),
            sync_run(2, "2026-12-23 12:00:00"),
        ];
        let jobs = vec![
            job_run(1, "search_and_trash", "2026-12-23 11:00:00"),
            job_run(2, "future_kind", "2026-12-23 13:00:00"),
        ];
        let entries = merge_entries(&sync, &jobs);
        let keys = entries
            .iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["sync-2", "job-1", "sync-1"]);
    }

    #[test]
    fn history_metrics_distinguish_one_error_and_unknown_counts() {
        let mut sync = sync_run(1, "2026-12-23 10:00:00");
        sync.photos_uploaded = 1234;
        for (failed, label) in [(0, "0 errors"), (1, "1 error"), (2, "2 errors")] {
            sync.photos_failed = failed;
            let (summary, counts) = HistoryEntry::from_sync(&sync).summary_and_counts();
            assert!(summary.is_none());
            assert_eq!(counts, ["1,234 uploaded", "0 filtered", label]);
        }
        let mut job = job_run(2, "search_and_trash", "2026-12-23 11:00:00");
        job.processed = Some(1234);
        job.failed = Some(0);
        let (summary, counts) = HistoryEntry::from_job(&job).unwrap().summary_and_counts();
        assert_eq!(summary.as_deref(), Some("done"));
        assert_eq!(counts, ["Processed: 1,234", "Failed: 0"]);
    }

    #[test]
    fn search_history_labels_only_measured_search_counts() {
        let mut job = job_run(2, "search_and_trash", "2026-12-23 11:00:00");
        job.processed = Some(2);
        job.matched = Some(3);
        job.skipped = Some(5);
        job.failed = Some(0);
        job.remaining = Some(1);
        let labels =
            |job: &JobRunRecord| HistoryEntry::from_job(job).unwrap().summary_and_counts().1;
        assert_eq!(
            labels(&job),
            [
                "Trashed: 2",
                "Skipped: 5",
                "Failed: 0",
                "Matched: 3",
                "Not completed: 1"
            ]
        );
        job.processed = None;
        job.failed = None;
        job.remaining = None;
        job.dry_run = true;
        assert_eq!(labels(&job), ["Skipped: 5", "Matched: 3"]);
        // Legacy receipts counted only excluded hits; the generic label still
        // describes these values without claiming an unavailable breakdown.
        job.skipped = Some(2);
        assert_eq!(labels(&job), ["Skipped: 2", "Matched: 3"]);
        job.kind = "search_and_archive".into();
        assert_eq!(labels(&job), ["Skipped: 2", "Matched: 3"]);
    }

    #[test]
    fn a_summary_that_repeats_the_error_stays_collapsed() {
        let diagnostic = "provider said 403 with a private path";
        assert_eq!(visible_summary(diagnostic, Some(diagnostic)), None);
        assert_eq!(
            visible_summary("Trashed 2 items", Some(diagnostic)),
            Some("Trashed 2 items")
        );
        assert_eq!(visible_summary("done", None), Some("done"));
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn history_pulses_only_the_exact_unfinished_run_id(cx: &mut gpui::TestAppContext) {
        use crate::ui_tests::{runtime, tick};
        use w2g_desktop::types::ActiveJobDto;

        let home = tempfile::tempdir().unwrap();
        let runtime = runtime(home.path());
        let mut app = runtime.app_state_sync();
        // 01:59 EDT precedes 01:01 EST during the New York fall-back fold.
        let mut run = sync_run(1, "2026-11-01T05:59:00Z");
        run.status = None;
        let report = HistoryReport {
            entries: vec![HistoryEntry::from_sync(&run)],
        };
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| HistoryPane::new(runtime, window, cx));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        tick(cx, 500); // Drain the initial loading skeleton's frame.
        let assert_status = |cx: &mut gpui::VisualTestContext, status: &str| {
            cx.run_until_parked();
            cx.update(|window, app| {
                let tree = window.debug_a11y_tree_json().unwrap();
                assert!(tree.contains(tr(status)));
                assert_eq!(tree.contains(tr("Running")), status == "Running");
                let info = app.theme().info;
                let halo = window.painted_quads().into_iter().find_map(|quad| {
                    let color = quad.border_color;
                    (quad.border_widths != Default::default()
                        && color.h == info.h
                        && color.s == info.s
                        && color.l == info.l
                        && color.a > 0.
                        && color.a < info.a)
                        .then_some(color.a)
                });
                assert_eq!(halo.is_some(), status == "Running");
                halo
            })
        };
        app.active_job = Some(ActiveJobDto {
            id: 9,
            run_id: None,
            kind: JobKind::Sync,
            started_at: "2026-11-01 01:01:00".into(),
            stop_requested: false,
            dry_run: false,
            scope: None,
            progress: Default::default(),
        });
        pane.update(cx, |pane, cx| {
            pane.update_report(&app, Some(Ok(report)), cx)
        });
        assert_status(cx, "Unfinished");
        // Force a same-second tie in the host time zone without changing it.
        app.active_job.as_mut().unwrap().started_at =
            format!("{}:00", local_db_stamp(&run.started_at));
        for run_id in [None, Some(2)] {
            app.active_job.as_mut().unwrap().run_id = run_id;
            pane.update(cx, |pane, cx| pane.update_report(&app, None, cx));
            assert_status(cx, "Unfinished");
            assert_eq!(tick(cx, 500), 0);
        }
        app.active_job.as_mut().unwrap().run_id = Some(1);
        pane.update(cx, |pane, cx| pane.update_report(&app, None, cx));
        let initial = assert_status(cx, "Running").unwrap();
        tick(cx, 120);
        assert!(assert_status(cx, "Running").unwrap() < initial);
        app.active_job = None;
        pane.update(cx, |pane, cx| pane.update_report(&app, None, cx));
        assert_status(cx, "Unfinished");
        assert_eq!(tick(cx, 500), 0);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn persisted_partial_cleanup_history_renders_both_languages(cx: &mut gpui::TestAppContext) {
        use w2g_db::{NewJobRun, SyncDatabase};
        use w2g_studio_core::{
            locale,
            preferences::{Language, Style},
            theme,
        };

        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("state.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let source: JobText = serde_json::from_value(serde_json::json!({
            "key": "{} {}",
            "args": {"Messages": [
                JobText::new(
                    "Found {} · Matched uploads {} · Eligible {} · Skipped {}",
                    ["6".into(), "4".into(), "4".into(), "2".into()],
                ),
                JobText::new(
                    "({} without a matching local key, {} marked trashed locally, {} with another local status, {} album-filtered, {} already archived)",
                    ["0".into(), "1".into(), "1".into(), "0".into(), "0".into()],
                )
            ]}
        }))
        .unwrap();
        for (kind, main, detail, processed, skipped, matched) in [
            (
                JobKind::SearchAndTrash,
                JobText::new(
                    "Search apply stopped: {} trashed, {} failed, {} not completed.",
                    ["2".into(), "0".into(), "1".into()],
                ),
                serde_json::from_value(serde_json::json!({
                    "key": "{} {}",
                    "args": {"Messages": [
                        JobText::new(
                            "Found {} · Uploaded {} · Eligible {} · Skipped {}",
                            ["8".into(), "5".into(), "3".into(), "5".into()],
                        ),
                        {
                            "key": "({} not uploaded, {} album-filtered, {} already archived)",
                            "args": {"Literal": ["3", "2", "0"]}
                        }
                    ]}
                }))
                .unwrap(),
                2,
                5,
                3,
            ),
            (
                JobKind::SearchAndArchive,
                JobText::new(
                    "Search apply stopped: {} archived, {} failed, {} not completed.",
                    ["3".into(), "0".into(), "1".into()],
                ),
                source,
                3,
                2,
                4,
            ),
            (
                JobKind::ArchiveToTrash,
                JobText::new(
                    "Archive apply stopped: {} of {} trashed, {} failed, {} not completed.",
                    ["3".into(), "4".into(), "0".into(), "1".into()],
                ),
                JobText::new(
                    "Archive skipped: {} with no matching local key · {} not uploaded · {} already marked trashed locally",
                    ["1".into(), "1".into(), "0".into()],
                ),
                3,
                2,
                4,
            ),
        ] {
            // Same persisted multi-message JobText contract exercised by the
            // desktop worker's receipt/restart regression, read by a fresh pane.
            let summary = serde_json::json!({
                "key": "{}\n{}",
                "args": {"Messages": [main, detail]}
            });
            db.job_runs
                .insert(&NewJobRun {
                    kind: kind.as_str().into(),
                    outcome: JobOutcomeKind::ApplyIncomplete.as_str().into(),
                    ok: false,
                    interrupted: false,
                    dry_run: false,
                    started_at: "2027-01-01 10:00:00".into(),
                    finished_at: "2027-01-01 10:01:00".into(),
                    summary: summary.to_string(),
                    error: None,
                    scope: None,
                    phase: Some(kind.as_str().into()),
                    processed: Some(processed),
                    skipped: Some(skipped),
                    failed: Some(0),
                    matched: Some(matched),
                    remaining: Some(1),
                })
                .unwrap();
        }
        db.close();

        let runtime = crate::ui_tests::runtime(home.path());
        let report = HistoryReport::read(&path).expect("read persisted History after restart");
        assert_eq!(report.entries.len(), 3);
        assert!(report.entries.iter().all(|entry| {
            entry.error.is_none()
                && matches!(
                    entry.status,
                    HistoryStatus::Job(JobOutcomeKind::ApplyIncomplete)
                )
                && matches!(&entry.summary, HistorySummary::Job(_))
        }));

        let _locale = locale::lock_component_locale_for_test();
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| HistoryPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        // Use a known read from this fresh database, not an in-memory worker receipt.
        pane.update(cx, |pane, cx| {
            pane.report = Some(report);
            cx.notify();
        });
        for (language, expected) in [
            (
                Language::En,
                [
                    "Search apply stopped: 2 trashed, 0 failed, 1 not completed.",
                    "Search apply stopped: 3 archived, 0 failed, 1 not completed.",
                    "Archive apply stopped: 3 of 4 trashed, 0 failed, 1 not completed.",
                    "Found 6 · Matched uploads 4 · Eligible 4 · Skipped 2 (0 without a matching local key, 1 marked trashed locally, 1 with another local status, 0 album-filtered, 0 already archived)",
                    "Found 8 · Uploaded 5 · Eligible 3 · Skipped 5 (3 without an active upload record, 2 album-filtered, 0 already archived)",
                    "Skipped: 5",
                    "Archive skipped: 1 with no matching local key · 1 not uploaded · 0 already marked trashed locally",
                ],
            ),
            (
                Language::Vi,
                [
                    "Đã dừng áp dụng kết quả tìm kiếm: 2 mục đã chuyển vào thùng rác, 0 lỗi, 1 chưa hoàn tất.",
                    "Đã dừng áp dụng kết quả tìm kiếm: 3 mục đã lưu trữ, 0 lỗi, 1 chưa hoàn tất.",
                    "Đã dừng xử lý Kho lưu trữ: đã chuyển vào thùng rác 3 trong 4 mục, 0 lỗi, 1 chưa hoàn tất.",
                    "Tìm thấy 6 · Khớp 4 ảnh đã tải lên · Đủ điều kiện 4 · Bỏ qua 2 (0 không khớp khóa trên máy, 1 đã đánh dấu vào thùng rác trên máy, 1 có trạng thái khác trên máy, 0 bị lọc theo album, 0 đã lưu trữ)",
                    "Tìm thấy 8 · Đã tải lên 5 · Đủ điều kiện 3 · Bỏ qua 5 (3 không khớp bản ghi ở trạng thái đã tải lên, 2 bị lọc theo album, 0 đã lưu trữ)",
                    "Đã bỏ qua: 5",
                    "Lưu trữ bỏ qua: 1 không có khóa cục bộ trùng khớp · 1 chưa tải lên · 0 đã được đánh dấu vào thùng rác cục bộ",
                ],
            ),
        ] {
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = language;
                theme::update(app, style, window.appearance());
                window.refresh();
            });
            cx.run_until_parked();
            let tree = cx
                .update(|window, app| {
                    window.draw(app).clear(app);
                    window.debug_a11y_tree_json()
                })
                .expect("History accessibility tree");
            for text in expected {
                assert!(tree.contains(text), "missing receipt {text:?}: {tree}");
            }
            assert!(!tree.contains("Out-of-scope hits:"));
            assert!(!tree.contains("Lượt khớp ngoài phạm vi:"));
            assert!(!tree.contains(language.translate("Show error details")));
        }
    }

    #[cfg(all(feature = "gpui-ui-test", feature = "studio-demo", debug_assertions))]
    #[gpui::test]
    fn history_error_is_accessible_only_after_disclosure(cx: &mut gpui::TestAppContext) {
        use w2g_db::demo::{self, Scenario};
        use w2g_studio_core::{
            locale,
            preferences::{Language, Style},
            theme,
        };

        const DIAGNOSTIC: &str = "HTTP 503 · sample service temporarily unavailable";
        let temp = tempfile::tempdir().expect("isolated demo home");
        demo::create(
            &temp.path().join("demo.sqlite3"),
            Scenario::Errors,
            jiff::Timestamp::now(),
        )
        .expect("seed demo history");
        let runtime = DesktopRuntime::demo(temp.path(), Scenario::Errors);
        let _locale = locale::lock_component_locale_for_test();
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| HistoryPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();

        let assert_tree = |cx: &mut gpui::VisualTestContext, expanded| {
            let tree = cx
                .update(|window, app| {
                    let mut style = Style::current(app);
                    style.language = Language::En;
                    theme::update(app, style, window.appearance());
                    window.refresh();
                    window.draw(app).clear(app);
                    window.debug_a11y_tree_json()
                })
                .expect("read History accessibility tree");
            let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse tree");
            let nodes = tree["nodes"].as_object().expect("node map");
            assert!(nodes.values().any(|node| {
                node["aria"]["role"] == "Heading" && node["aria"]["label"] == "Run history"
            }));
            assert!(
                nodes
                    .values()
                    .any(|node| node["aria"]["value"] == "23 uploaded · 5 filtered · 1 error")
            );
            let label = if expanded {
                "Hide error details"
            } else {
                "Show error details"
            };
            assert!(nodes.values().any(|node| {
                let aria = &node["aria"];
                aria["role"] == "Button" && aria["label"] == label && aria["expanded"] == expanded
            }));
            assert_eq!(
                nodes.values().any(|node| {
                    node["aria"]["label"] == DIAGNOSTIC || node["aria"]["value"] == DIAGNOSTIC
                }),
                expanded
            );
        };
        assert_tree(cx, false);
        let run = cx
            .debug_bounds("history-run-sync-18")
            .expect("latest run row");
        assert!(run.size.width <= cx.update(|window, _| window.rem_size() * 68.));
        for expanded in [true, false] {
            let toggle = cx
                .debug_bounds("history-error-sync-18")
                .expect("latest failed run control");
            cx.simulate_click(toggle.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert_tree(cx, expanded);
        }
    }

    #[cfg(all(feature = "gpui-ui-test", feature = "studio-demo", debug_assertions))]
    #[gpui::test]
    fn history_keyboard_disclosures_keep_errors_scoped_to_each_run(cx: &mut gpui::TestAppContext) {
        let home = tempfile::tempdir().unwrap();
        let runtime = DesktopRuntime::demo(home.path(), w2g_db::demo::Scenario::Errors);
        cx.update(|app| {
            gpui_component::init(app);
            app.set_reduce_motion(true);
        });
        let (pane, cx) = cx.add_window_view(|window, cx| HistoryPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(960.), px(560.)));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            let entries = [2, 1]
                .into_iter()
                .map(|id| {
                    let mut run = sync_run(id, "2026-12-23 10:00:00");
                    run.status = Some(RunStatus::Failed);
                    run.error_message = Some(format!("Diagnostic for run {id}"));
                    HistoryEntry::from_sync(&run)
                })
                .collect();
            pane.report = Some(HistoryReport { entries });
            cx.notify();
        });
        cx.run_until_parked();
        let first = cx.debug_bounds("history-run-sync-2").unwrap();
        let next = cx.debug_bounds("history-run-sync-1").unwrap();
        assert_eq!(first.bottom(), next.top());
        assert_eq!((first.left(), first.right()), (next.left(), next.right()));
        let press = |cx: &mut gpui::VisualTestContext, key: &'static str| {
            let focus = cx
                .update(|window, app| window.focused(app))
                .expect("focus a disclosure");
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            cx.run_until_parked();
            assert_eq!(cx.update(|window, app| window.focused(app)), Some(focus));
        };
        cx.update(Window::blur);
        cx.update(Window::focus_next);
        press(cx, "enter");
        assert!(cx.debug_bounds("history-error-text-sync-2").is_some());
        assert!(cx.debug_bounds("history-error-text-sync-1").is_none());
        cx.update(Window::focus_next);
        press(cx, "space");
        assert!(cx.debug_bounds("history-error-text-sync-2").is_some());
        assert!(cx.debug_bounds("history-error-text-sync-1").is_some());
        cx.update(Window::focus_prev);
        press(cx, "space");
        assert!(cx.debug_bounds("history-error-text-sync-2").is_none());
        assert!(cx.debug_bounds("history-error-text-sync-1").is_some());
    }

    #[test]
    fn a_failed_read_is_retried_for_the_same_database_version() {
        // The failed read leaves the previous version cached...
        assert!(should_reload(Some("v1"), "v2", false, false));
        // ...while a version that was read successfully is not read again.
        assert!(!should_reload(Some("v2"), "v2", false, false));
        // During a job, the interval throttles retries instead of dropping them.
        assert!(!should_reload(Some("v1"), "v2", true, false));
        assert!(should_reload(Some("v1"), "v2", true, true));
        assert!(should_reload(None, "v1", false, false));
    }
}
