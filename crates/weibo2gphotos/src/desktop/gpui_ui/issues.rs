//! Retry and failure triage plus recent sync history. Recovery itself stays in Photos.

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
    tag::Tag,
    v_flex,
};
use w2g_core::{datetime::parse_stored_datetime, models::RunStatus};
use w2g_db::queries::overview::RECENT_RUNS_LIMIT;
use w2g_db::{DbError, FailureClass, FailuresPayload, ReadOnlyDb, SyncRunRecord};

use super::{
    StudioRoute,
    theme::{Tone, paint_scope, tone},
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

    fn failure_groups(&self, entity: &Entity<Self>, cx: &App) -> GroupBox {
        let mut column = GroupBox::new()
            .fill()
            .id("issues-failure-groups")
            .min_w_0()
            .w_full()
            .title(section_heading("Photos needing attention"));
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
        column = column
            .child(note("Open a group for source errors and photo examples."))
            .child(
                div()
                .flex()
                .flex_wrap()
                .gap_2()
                // Use Kit's neutral foreground in both themes; text names each state.
                .child(Tag::secondary().child(format!("{} retrying", failures.retrying_total)))
                .child(Tag::secondary().child(format!("{} failed", failures.dead_total)))
                .when(failures.truncated, |row| {
                    row.child(note("Showing a sample"))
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
                    .title("Photo examples")
                    .children(
                        group
                            .examples
                            .iter()
                            .map(|photo| Self::photo_example(photo, entity, cx)),
                    )
                    .when(group.examples.is_empty(), |detail| {
                        detail.child(note("No photo examples in this group."))
                    }),
            );
        }
        row
    }

    fn photo_example(photo: &w2g_db::FailureExample, entity: &Entity<Self>, cx: &App) -> Div {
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
                    .child(note("Source error"))
                    .child(
                        div()
                            .text_sm()
                            .whitespace_normal()
                            .text_color(cx.theme().foreground)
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
                    .accessibility_label(accessible_name),
                ),
            )
    }

    fn sync_history(&self, entity: &Entity<Self>, cx: &App) -> GroupBox {
        let mut column = GroupBox::new()
            .fill()
            .id("issues-sync-history")
            .min_w(px(305.))
            .flex_1()
            .title(section_heading("Sync history"));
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
        column = column.child(note(format!("Last {} runs", report.runs.len())));
        column.children(report.runs.iter().map(|run| self.run_row(run, entity, cx)))
    }

    fn run_row(&self, run: &SyncRunRecord, entity: &Entity<Self>, cx: &App) -> gpui::Stateful<Div> {
        let id = run.run_id;
        let status = run
            .status
            .map_or("No completion recorded", RunStatus::as_str);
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
        let mut row = v_flex()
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
                            .child(gpui::text!(format!("Run #{id}"))),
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
                    .child(note(gpui::text!(format!(
                        "{} uploaded · {} filtered · {} errors",
                        super::number(run.photos_uploaded),
                        super::number(run.photos_rejected),
                        super::number(run.photos_failed)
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
                                "Hide error details"
                            } else {
                                "Show error details"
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
        let wide = super::content_viewport(window).width >= px(960.);
        let actions = [
            ("Pending photos", "pending"),
            ("Failed photos", "failed"),
            ("Review duplicates", "duplicate"),
            ("Open trash", "trashed"),
        ];
        let shortcuts = GroupBox::new()
            .fill()
            .id("issues-open-in-photos")
            .min_w_0()
            .w_full()
            .title(section_heading("Open in Photos"))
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
        let mut content = v_flex().gap_4().px_5().pt_1().pb_5();
        if let Some(app) = &self.app {
            if let Some(job) = app
                .active_job
                .as_ref()
                .filter(|job| job.kind == JobKind::Sync)
            {
                content = content.child(live_sync(job));
            }
            if let Some(config_error) = &app.config_error {
                content = content.child(
                    Alert::warning("issues-config-warning", config_error.clone())
                        .title("Configuration parse warning"),
                );
            }
            if !app.db_exists {
                content = content.child(
                    Alert::info(
                        "issues-new-library",
                        "Add an album and run a sync to start tracking issues.",
                    )
                    .title("New workspace"),
                );
            }
        }
        if let Some(error) = &self.error {
            let retry = entity.clone();
            content = content.child(
                v_flex()
                    .gap_2()
                    .child(
                        Alert::error("issues-read-error", error.clone())
                            .title("Could not load issues"),
                    )
                    .when(self.report.is_some(), |layout| {
                        layout.child(note("Showing the last available results."))
                    })
                    .child(
                        h_flex().child(
                            Button::new("issue-retry-read")
                                .secondary()
                                .label("Retry")
                                .on_click(move |_, _, cx| {
                                    retry.update(cx, |pane, cx| {
                                        pane.loaded_version = None;
                                        pane.last_read = None;
                                        pane.refresh(cx);
                                    });
                                }),
                        ),
                    ),
            );
        }
        content = content.child(
            div()
                .flex()
                .items_start()
                .gap_4()
                .when(!wide, Styled::flex_col)
                .child(
                    v_flex()
                        .min_w_0()
                        .when_else(
                            wide,
                            |col| col.w(gpui::relative(0.36)).min_w(px(350.)).flex_none(),
                            Styled::w_full,
                        )
                        .gap_4()
                        .child(shortcuts)
                        .child(self.failure_groups(&entity, cx)),
                )
                .child(self.sync_history(&entity, cx).when(!wide, Styled::w_full)),
        );
        div()
            .id("issues-scroll")
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(content)
            .overflow_y_scrollbar()
    }
}

fn section_heading(text: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(text)
        .role(Role::Heading)
        .text_lg()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(gpui::text!(text))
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
    let phase = if job.stop_requested {
        "stopping"
    } else {
        job.progress.phase.as_str()
    };
    GroupBox::new()
        .fill()
        .id("issues-live-sync")
        .title(section_heading(if job.dry_run {
            "Sync preview"
        } else {
            "Current sync"
        }))
        .child(note(gpui::text!(format!(
            "{phase} · {} filtered · {} errors",
            job.progress.photos_rejected, job.progress.photos_failed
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
