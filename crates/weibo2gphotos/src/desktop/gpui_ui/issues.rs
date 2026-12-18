//! Retry and failure triage plus recent sync history. Recovery itself stays in Photos.

use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::desktop::gpui_ui::theme::{Tone, card, eyebrow, paint_scope, tone};
use chrono::Local;
use gpui::{
    App, ClickEvent, Div, Entity, IntoElement, KeyDownEvent, Render, Role, Task, Window, div,
    prelude::*, px,
};
use w2g_core::{datetime::parse_stored_datetime, models::RunStatus};
use w2g_db::queries::overview::RECENT_RUNS_LIMIT;
use w2g_db::{DbError, FailureClass, FailuresPayload, ReadOnlyDb, SyncRunRecord};

use super::StudioRoute;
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
    task: Option<Task<()>>,
    pending: bool,
    expanded_groups: HashSet<String>,
    expanded_errors: HashSet<i64>,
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
            task: None,
            pending: false,
            expanded_groups: HashSet::new(),
            expanded_errors: HashSet::new(),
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

    fn failure_groups(&self, entity: &Entity<Self>) -> Div {
        let mut column = card()
            .min_w(px(305.))
            .flex_1()
            .child(section_heading("Photos needing attention"))
            .child(note("Open a group for source errors and photo examples."));
        let Some(failures) = self
            .report
            .as_ref()
            .and_then(|report| report.failures.as_ref())
        else {
            return column.child(if self.report.is_some() {
                empty_state(
                    "No retrying or failed photos",
                    "Any problems found during sync will show here.",
                )
            } else if self.error.is_some() {
                empty_state(
                    "Photo issues are unavailable",
                    "Use Retry to read the library again.",
                )
            } else {
                empty_state("Checking for issues…", "Reading the local library.")
            });
        };
        if failures.classes.is_empty() {
            return column.child(empty_state(
                "No retrying or failed photos",
                "Any problems found during sync will show here.",
            ));
        }
        column = column.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(status(
                    format!("{} retrying", failures.retrying_total),
                    if failures.retrying_total > 0 {
                        Tone::Warning
                    } else {
                        Tone::Muted
                    },
                ))
                .child(status(
                    format!("{} failed", failures.dead_total),
                    if failures.dead_total > 0 {
                        Tone::Danger
                    } else {
                        Tone::Muted
                    },
                ))
                .when(failures.truncated, |row| {
                    row.child(note("Showing a sample"))
                }),
        );
        column.children(
            failures
                .classes
                .iter()
                .map(|group| self.failure_group(group, entity)),
        )
    }

    fn failure_group(&self, group: &FailureClass, entity: &Entity<Self>) -> Div {
        let counts = format!("{} retrying · {} failed", group.retrying, group.dead);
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
        let mut row = div().flex().flex_col().gap_1().child(
            issue_control(selector.clone(), label, open, move |cx| {
                on_toggle.update(cx, |pane, cx| {
                    toggle(&mut pane.expanded_groups, group_key.clone());
                    cx.notify();
                });
            })
            .aria_expanded(open)
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .child(disclosure(open))
            .child(category)
            .child(note(counts).flex_none().whitespace_nowrap())
            .debug_selector(move || selector),
        );
        if open {
            row = row.child(
                inset()
                    .child(eyebrow("PHOTO EXAMPLES"))
                    .children(
                        group
                            .examples
                            .iter()
                            .map(|photo| Self::photo_example(photo, entity)),
                    )
                    .when(group.examples.is_empty(), |detail| {
                        detail.child(note("No photo examples in this group."))
                    }),
            );
        }
        row
    }

    fn photo_example(photo: &w2g_db::FailureExample, entity: &Entity<Self>) -> Div {
        let filename = photo.filename.as_deref().unwrap_or(&photo.pid);
        let attempts = format!("{} attempts", photo.attempts);
        let stamp = local_db_stamp(&photo.updated_at);
        let metadata = if stamp.trim().is_empty() {
            attempts
        } else {
            format!("{attempts} · {stamp}")
        };
        let accessible_name = format!("Open photo: {filename} · {metadata}");
        div()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(tone(Tone::Border))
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
                    .child(eyebrow("SOURCE ERROR"))
                    .child(
                        div()
                            .text_sm()
                            .whitespace_normal()
                            .text_color(tone(Tone::Danger))
                            .child(error.clone()),
                    )
            }))
            .child(
                div().flex().child(
                    route_button(
                        entity,
                        format!("issue-photo-{}-{}", photo.uid, photo.pid),
                        "Open photo".to_owned(),
                        failure_example_route(photo),
                    )
                    .aria_label(accessible_name),
                ),
            )
    }

    fn sync_history(&self, entity: &Entity<Self>) -> Div {
        let mut column = card()
            .min_w(px(305.))
            .flex_1()
            .child(section_heading("Sync history"));
        let Some(report) = &self.report else {
            return column.child(if self.error.is_some() {
                empty_state(
                    "Sync history is unavailable",
                    "Use Retry to read the library again.",
                )
            } else {
                empty_state("Loading sync history…", "Reading recent runs.")
            });
        };
        if report.runs.is_empty() {
            return column.child(empty_state(
                "No sync history yet",
                "Completed and interrupted runs will appear here.",
            ));
        }
        let active = self
            .app
            .as_ref()
            .and_then(|app| app.active_job.as_ref())
            .filter(|job| job.kind == JobKind::Sync);
        column = column.child(note(format!("Last {} runs", report.runs.len())));
        column.children(
            report
                .runs
                .iter()
                .enumerate()
                .map(|(index, run)| self.run_row(run, overlay_job(run, index, active), entity)),
        )
    }

    fn run_row(
        &self,
        run: &SyncRunRecord,
        live: Option<&ActiveJobDto>,
        entity: &Entity<Self>,
    ) -> Div {
        let (badge, rejected, failed) = run_counters(run, live);
        let duration = run.duration_sec.map_or_else(
            || {
                if live.is_some() {
                    "Live".into()
                } else {
                    "—".into()
                }
            },
            |seconds| format!("{seconds:.1}s"),
        );
        let badge_tone = match run.status {
            Some(RunStatus::Failed) => Tone::Danger,
            Some(RunStatus::Interrupted) => Tone::Warning,
            _ if failed > 0 => Tone::Warning,
            Some(RunStatus::Completed) => Tone::Success,
            None => Tone::Accent,
        };
        let mut row = inset()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(format!("Run #{}", run.run_id)),
                    )
                    .child(status(badge, badge_tone)),
            )
            .child(note(format!(
                "{duration} · {}",
                local_db_stamp(&run.started_at)
            )))
            .child(note(format!(
                "{} uploaded · {rejected} filtered · {failed} errors",
                run.photos_uploaded
            )))
            .children(run.mode.as_ref().map(|mode| note(mode.clone())));
        if let Some(error) = &run.error_message {
            let id = run.run_id;
            let open = self.expanded_errors.contains(&id);
            let entity = entity.clone();
            let preview = error_preview(error, open);
            row = row.child(
                issue_control(
                    format!("run-error-{id}"),
                    preview.clone(),
                    open,
                    move |cx| {
                        entity.update(cx, |pane, cx| {
                            toggle(&mut pane.expanded_errors, id);
                            cx.notify();
                        });
                    },
                )
                .aria_expanded(open)
                .flex()
                .items_start()
                .gap_2()
                .child(disclosure(open))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .whitespace_normal()
                        .text_color(tone(Tone::Danger))
                        .child(preview),
                ),
            );
        }
        row
    }
}

impl Render for IssuesPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let actions = [
            ("Pending photos", "pending"),
            ("Failed photos", "failed"),
            ("Review duplicates", "duplicate"),
            ("Open trash", "trashed"),
        ];
        let mut content = div()
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .id("issues-heading")
                            .role(Role::Heading)
                            .text_size(px(28.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("Issues"),
                    )
                    .child(note(
                        "Find photos that need attention and see how recent syncs ended.",
                    )),
            )
            .child(
                card().child(eyebrow("OPEN IN PHOTOS")).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(actions.into_iter().map(|(label, status)| {
                            route_button(
                                &entity,
                                format!("issue-filter-{status}"),
                                label.to_owned(),
                                StudioRoute::PhotosStatus(status.into()),
                            )
                        })),
                ),
            );
        if let Some(app) = &self.app {
            if let Some(config_error) = &app.config_error {
                content = content.child(
                    card()
                        .child(
                            section_heading("Configuration parse warning")
                                .text_color(tone(Tone::Warning)),
                        )
                        .child(note(config_error.clone())),
                );
            }
            if !app.db_exists {
                content = content.child(card().child(section_heading("New workspace")).child(
                    note("Add an album and run a sync to start tracking issues."),
                ));
            }
        }
        if let Some(error) = &self.error {
            let retry = entity.clone();
            content = content.child(
                card()
                    .child(section_heading("Could not load issues").text_color(tone(Tone::Danger)))
                    .child(note(error.clone()))
                    .when(self.report.is_some(), |card| {
                        card.child(note("Showing the last available results."))
                    })
                    .child(
                        div().flex().child(
                            issue_control("issue-retry-read", "Retry", false, move |cx| {
                                retry.update(cx, |pane, cx| {
                                    pane.loaded_version = None;
                                    pane.last_read = None;
                                    pane.refresh(cx);
                                });
                            })
                            .child("Retry"),
                        ),
                    ),
            );
        }
        content = content.child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap_4()
                .child(self.failure_groups(&entity))
                .child(self.sync_history(&entity)),
        );
        div()
            .id("issues-scroll")
            .size_full()
            .overflow_y_scroll()
            .bg(tone(Tone::Canvas))
            .text_color(tone(Tone::Text))
            .child(content)
    }
}

fn section_heading(text: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(text)
        .role(Role::Heading)
        .text_size(px(16.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

fn note(text: impl IntoElement) -> Div {
    div().text_sm().text_color(tone(Tone::Muted)).child(text)
}

fn status(text: impl IntoElement, color: Tone) -> Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(tone(color))
        .bg(tone(Tone::Inset))
        .rounded_md()
        .px_2()
        .py_1()
        .child(text)
}

fn inset() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .min_w_0()
        .rounded_md()
        .p_3()
        .bg(tone(Tone::Inset))
}

fn empty_state(heading: &'static str, detail: &'static str) -> Div {
    inset()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(heading),
        )
        .child(note(detail))
}

fn disclosure(open: bool) -> Div {
    div()
        .w(px(13.))
        .flex_none()
        .text_sm()
        .text_color(tone(Tone::Accent))
        .child(if open { "▾" } else { "▸" })
}

fn issue_control(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    selected: bool,
    activate: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<Div> {
    let activate = Rc::new(activate);
    let keyboard_activate = Rc::clone(&activate);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .focusable()
        .tab_index(0)
        .cursor_pointer()
        .rounded_md()
        .border_1()
        .border_color(tone(Tone::Border))
        .bg(tone(if selected {
            Tone::Selected
        } else {
            Tone::Surface
        }))
        .px_2()
        .py_1()
        .text_sm()
        .hover(|style| style.bg(tone(Tone::Hover)))
        .focus_visible(|style| style.border_color(tone(Tone::Accent)))
        .on_click(move |_: &ClickEvent, _, cx| activate(cx))
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if !event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                keyboard_activate(cx);
            }
        })
}

fn route_button(
    entity: &Entity<IssuesPane>,
    id: String,
    label: String,
    route: StudioRoute,
) -> gpui::Stateful<Div> {
    let entity = entity.clone();
    issue_control(id.clone(), label.clone(), false, move |cx| {
        entity.update(cx, |_, cx| cx.emit(route.clone()));
    })
    .child(label)
    .debug_selector(move || id)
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

fn overlay_job<'a>(
    run: &SyncRunRecord,
    index: usize,
    active: Option<&'a ActiveJobDto>,
) -> Option<&'a ActiveJobDto> {
    if index == 0 && run.status.is_none() && run.completed_at.is_none() {
        active.filter(|job| !job.dry_run)
    } else {
        None
    }
}

fn run_counters(run: &SyncRunRecord, live: Option<&ActiveJobDto>) -> (&'static str, i64, i64) {
    match live {
        Some(job) => (
            if job.stop_requested {
                "stopping"
            } else {
                job.progress.phase.as_str()
            },
            run.photos_rejected
                .max(i64::try_from(job.progress.photos_rejected).unwrap_or(i64::MAX)),
            run.photos_failed
                .max(i64::try_from(job.progress.photos_failed).unwrap_or(i64::MAX)),
        ),
        None => (
            run.status.map_or("running", RunStatus::as_str),
            run.photos_rejected,
            run.photos_failed,
        ),
    }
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

        let active = ActiveJobDto {
            id: 1,
            kind: JobKind::Sync,
            started_at: String::new(),
            stop_requested: false,
            dry_run: false,
            progress: crate::desktop::types::JobProgressDto {
                phase: crate::desktop::types::JobPhase::Uploading,
                photos_rejected: 5,
                photos_failed: 2,
                ..Default::default()
            },
        };
        let live = overlay_job(first, 0, Some(&active));
        assert_eq!(run_counters(first, live), ("uploading", 5, 2));
        assert!(overlay_job(first, 1, Some(&active)).is_none());
        let mut preview = active.clone();
        preview.dry_run = true;
        let visible = run_counters(first, overlay_job(first, 0, Some(&preview)));
        assert_eq!(
            visible,
            ("running", 0, 0),
            "a preview cannot relabel or add counters to the existing SQLite audit row",
        );
        let mut completed = first.clone();
        completed.status = Some(RunStatus::Completed);
        assert!(overlay_job(&completed, 0, Some(&active)).is_none());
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
