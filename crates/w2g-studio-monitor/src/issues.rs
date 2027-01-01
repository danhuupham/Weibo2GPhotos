//! Retry and failure triage. Run history lives in History; recovery lives in Photos.

use crate::entrance::{Banner, ListEntrance};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};
use w2g_studio_core::icons;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};

use gpui::{App, Div, Entity, IntoElement, Render, Role, Task, Window, div, prelude::*, rems};
use gpui_component::{
    ActiveTheme, Disableable, IconName, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    scroll::ScrollableElement,
    skeleton::Skeleton,
    v_flex,
};
use w2g_core::datetime::parse_stored_datetime;
use w2g_db::{DbError, FailureClass, FailuresPayload, ReadOnlyDb};

use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{ActiveJobDto, AppStateDto, JobKind};
use w2g_studio_core::{
    motion::{self, HoverIconExt as _},
    route::StudioRoute,
    theme::{empty_state as themed_empty_state, numeric_font_in, paint_scope},
};

const REFRESH_DURING_JOB: Duration = Duration::from_secs(5);

#[derive(Default)]
struct IssuesReport {
    failures: Option<FailuresPayload>,
}

impl IssuesReport {
    fn read(path: &Path) -> Result<Self, DbError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let library = ReadOnlyDb::open_for(path, "studio issues")?;
        Ok(Self {
            failures: Some(library.query_failures()?),
        })
    }
}

pub struct IssuesPane {
    runtime: DesktopRuntime,
    app: Option<AppStateDto>,
    loaded_version: Option<String>,
    last_read: Option<Instant>,
    report: Option<IssuesReport>,
    entrance: ListEntrance,
    error: Option<String>,
    task: Option<Task<()>>,
    pending: bool,
    expanded_groups: HashSet<String>,
}

impl std::fmt::Debug for IssuesPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuesPane")
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

impl gpui::EventEmitter<StudioRoute> for IssuesPane {}
impl gpui::EventEmitter<NoticeEvent> for IssuesPane {}

impl IssuesPane {
    pub fn new(runtime: DesktopRuntime, _: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let mut pane = Self {
            runtime,
            app: None,
            loaded_version: None,
            last_read: None,
            report: None,
            entrance: ListEntrance::default(),
            error: None,
            task: None,
            pending: false,
            expanded_groups: HashSet::new(),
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
                    self.entrance
                        .loaded(report.failures.as_ref().map_or(0, |f| f.classes.len()));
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

    fn failure_groups(
        &self,
        entity: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Stateful<Div> {
        let mut column = v_flex()
            .id("issues-failure-groups")
            .min_w_0()
            .w_full()
            .child(section_heading("issues-heading", tr("Photos needing attention")).pb_2());
        let Some(failures) = self
            .report
            .as_ref()
            .and_then(|report| report.failures.as_ref())
        else {
            return if self.report.is_some() {
                column.child(themed_empty_state(
                    IconName::CircleCheck,
                    tr("No retrying or failed photos"),
                    tr("Any problems found during sync will show here."),
                    cx,
                ))
            } else if self.error.is_some() {
                column.child(themed_empty_state(
                    IconName::TriangleAlert,
                    tr("Photo issues are unavailable"),
                    tr("Use Retry to read the library again."),
                    cx,
                ))
            } else {
                column.child(report_placeholder(
                    "issues-failures-loading",
                    tr("Checking for issues…"),
                    cx,
                ))
            };
        };
        if failures.classes.is_empty() {
            return column.child(themed_empty_state(
                IconName::CircleCheck,
                tr("No retrying or failed photos"),
                tr("Any problems found during sync will show here."),
                cx,
            ));
        }
        column = column.child(
            h_flex()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .pb_4()
                .child(
                    note(tr("Open a group for source errors and photo examples."))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(numeric_font_in(
                    note(message(
                        "{} retrying · {} failed",
                        &[&failures.retrying_total, &failures.dead_total],
                    ))
                    .ml_auto()
                    .font_weight(gpui::FontWeight::SEMIBOLD),
                    cx,
                ))
                .when(failures.truncated, |row| {
                    row.child(note(tr("Showing a sample")).text_color(cx.theme().muted_foreground))
                }),
        );
        column.children(failures.classes.iter().enumerate().map(|(ix, group)| {
            self.entrance
                .row(ix, self.failure_group(group, entity, window, cx))
        }))
    }

    fn failure_group(
        &self,
        group: &FailureClass,
        entity: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Stateful<Div> {
        let counts = message("{} retrying · {} failed", &[&group.retrying, &group.dead]);
        let label = format!("{} · {counts}", group.class);
        let open = self.expanded_groups.contains(&group.class);
        let group_key = group.class.clone();
        let selector = format!("issue-group-{group_key}");
        let on_toggle = entity.clone();
        let category = div()
            .min_w_0()
            .flex_grow_1()
            .flex_basis(rems(12.))
            .text_base()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(group.class.clone());
        let category = if open {
            category.whitespace_normal()
        } else {
            category.truncate()
        };
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        v_flex()
            .id(format!("issue-category-{}", group.class))
            .debug_selector(|| format!("issue-category-{}", group.class))
            .min_w_0()
            .py_1p5()
            .border_t_1()
            .border_color(border)
            .child(
                Button::new(selector.clone())
                    .ghost()
                    .aria_expanded(open)
                    .accessibility_id(selector.clone())
                    .accessibility_label(label)
                    .w_full()
                    .h_auto()
                    .min_h_9()
                    .px_2()
                    .py_2()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .whitespace_normal()
                            .gap_x_3()
                            .gap_y_1()
                            .child(category)
                            .child(numeric_font_in(
                                note(counts).min_w_0().text_color(muted),
                                cx,
                            )),
                    )
                    .debug_selector(move || selector)
                    .on_click(move |_, _, cx| {
                        on_toggle.update(cx, |pane, cx| {
                            toggle(&mut pane.expanded_groups, group_key.clone());
                            cx.notify();
                        });
                    })
                    .hover_icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    }),
            )
            .child(motion::reveal_vertical(
                format!("issue-details-reveal-{}", group.class),
                open,
                || {
                    v_flex()
                        .id("failure-photo-examples")
                        .min_w_0()
                        .pl_8()
                        .pr_2()
                        .pt_2()
                        .pb_3()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr("Photo examples")),
                        )
                        .children(group.examples.iter().map(|photo| {
                            Self::photo_example(
                                photo,
                                open.then_some(group.class.as_str()),
                                entity,
                                muted,
                                border,
                            )
                        }))
                        .when(group.examples.is_empty(), |detail| {
                            detail.child(note(tr("No photo examples in this group.")))
                        })
                        .into_any_element()
                },
                window,
                cx,
            ))
    }

    fn retry_button(
        button: Button,
        photo: &w2g_db::FailureExample,
        group: &str,
        entity: &Entity<Self>,
    ) -> Button {
        let target = photo.clone();
        let entity = entity.clone();
        let group = group.to_owned();
        let question = message(
            "Queue failed photo {} from Weibo UID {} for the next sync?",
            &[&target.pid, &target.uid],
        );
        button
            .accessibility_label(question.clone())
            .on_click(move |_, window, cx| {
                if !entity.read(cx).expanded_groups.contains(&group) {
                    return;
                }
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
                let group = group.clone();
                entity.update(cx, |_, cx| {
                    cx.spawn(async move |this, cx| {
                        if !matches!(answer.await, Ok(1)) {
                            return;
                        }
                        let Ok(Some(runtime)) = this.read_with(cx, |pane, _| {
                            pane.expanded_groups
                                .contains(&group)
                                .then(|| pane.runtime.clone())
                        }) else {
                            return;
                        };
                        let result = cx
                            .background_spawn(async move { runtime.retry_failed_sync(&target) })
                            .await;
                        let _ = this.update(cx, |pane, cx| {
                            let (level, detail) = match result {
                                Ok(()) => (
                                    NoticeLevel::Success,
                                    NoticeText::Label("Photo queued for the next sync."),
                                ),
                                Err(error) => (NoticeLevel::Error, error.into()),
                            };
                            cx.emit(NoticeEvent::Show(NoticeSource::Issues, level, detail));
                            pane.loaded_version = None;
                            pane.refresh(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                });
            })
    }

    fn photo_example(
        photo: &w2g_db::FailureExample,
        open_group: Option<&str>,
        entity: &Entity<Self>,
        muted: gpui::Hsla,
        border: gpui::Hsla,
    ) -> Div {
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
        let open = photo_action("issue-photo", photo, tr("Open photo"), open_group.is_some())
            .when_some(open_group, |button, group| {
                let entity = entity.clone();
                let group = group.to_owned();
                let route = failure_example_route(photo);
                button
                    .accessibility_label(message("Open photo: {} · {}", &[&filename, &metadata]))
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |pane, cx| {
                            if pane.expanded_groups.contains(&group) {
                                cx.emit(route.clone());
                            }
                        });
                    })
            });
        let details = v_flex()
            .id(format!("issue-details-{}-{}", photo.uid, photo.pid))
            .debug_selector(|| format!("issue-details-{}-{}", photo.uid, photo.pid))
            .flex_grow_1()
            .flex_basis(rems(22.))
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .items_baseline()
                    .flex_wrap()
                    .gap_x_2()
                    .child(
                        note(filename.to_owned())
                            .min_w_0()
                            .font_weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .child(div().text_xs().text_color(muted).child(metadata)),
            )
            .children(photo.last_error.as_ref().map(|error| {
                h_flex()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(gpui::text!(tr("Source error"))),
                    )
                    .child(
                        note(gpui::text!(error.clone()))
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal(),
                    )
            }));
        let actions =
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(open)
                .when(photo.status == "failed", |row| {
                    let retry =
                        photo_action("retry-failed", photo, tr("Retry…"), open_group.is_some());
                    row.child(retry.when_some(open_group, |button, group| {
                        Self::retry_button(button, photo, group, entity)
                    }))
                });
        h_flex()
            .flex_wrap()
            .gap_x_3()
            .gap_y_2()
            .border_t_1()
            .border_color(border)
            .pt_3()
            .child(details)
            .child(actions)
    }

    fn status_banners(&self, entity: &Entity<Self>) -> Vec<Banner> {
        let mut banners = Vec::new();
        if let Some(app) = &self.app {
            if let Some(job) = app
                .active_job
                .as_ref()
                .filter(|job| job.kind == JobKind::Sync)
            {
                banners.push(Banner::new("issues-sync-presence", live_sync(job)));
            }
            if let Some(config_error) = &app.config_error {
                banners.push(Banner::new(
                    "issues-config-presence",
                    Alert::warning("issues-config-warning", config_error.clone())
                        .title(tr("Configuration parse warning")),
                ));
            }
            if !app.db_exists {
                banners.push(Banner::new(
                    "issues-new-presence",
                    Alert::info(
                        "issues-new-library",
                        tr("Add an album and run a sync to start tracking issues."),
                    )
                    .title(tr("New workspace")),
                ));
            }
        }
        if let Some(error) = &self.error {
            let retry = entity.clone();
            banners.push(Banner::new(
                "issues-read-presence",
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
                                .label(tr("Retry"))
                                .icon(icons::REFRESH)
                                .on_click(move |_, _, cx| {
                                    retry.update(cx, |pane, cx| {
                                        pane.loaded_version = None;
                                        pane.last_read = None;
                                        pane.refresh(cx);
                                    });
                                }),
                        ),
                    ),
            ));
        }
        banners
    }
}

impl Render for IssuesPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        self.entrance.sample("issues-group", window, cx);
        let entity = cx.entity();
        let banners = self.status_banners(&entity);
        let content = v_flex()
            .w_full()
            .max_w(rems(68.))
            .mx_auto()
            .gap_4()
            .px_5()
            .pt_4()
            .pb_5()
            .children(banners)
            .child(self.failure_groups(&entity, window, cx));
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

fn section_heading(id: &'static str, text: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .role(Role::Heading)
        .aria_label(text)
        .text_lg()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(gpui::text!(text))
}

fn report_placeholder(id: &'static str, label: &'static str, cx: &App) -> gpui::Stateful<Div> {
    v_flex()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Status)
        .aria_label(label)
        .w_full()
        .gap_2()
        .child(Skeleton::new().h_8().rounded_md())
        .child(div().w_full().h_8().rounded_md().bg(cx.theme().skeleton))
}

fn note(text: impl IntoElement) -> Div {
    div().text_sm().child(text)
}

fn photo_action(
    prefix: &str,
    photo: &w2g_db::FailureExample,
    label: &'static str,
    open: bool,
) -> Button {
    let id = format!("{prefix}-{}-{}", photo.uid, photo.pid);
    let button = if open {
        Button::new(id.clone()).debug_selector(move || id)
    } else {
        // Keep Kit's exact geometry without retaining a previously focused action's handle.
        Button::new(format!("exit-{id}"))
            .disabled(true)
            .tab_stop(false)
            .role(None)
    };
    button.small().label(label)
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

fn live_sync(job: &ActiveJobDto) -> gpui::Stateful<Div> {
    let phase = crate::dashboard::job_phase(job);
    v_flex()
        .id("issues-live-sync")
        .gap_1()
        .child(section_heading(
            "issues-sync-heading",
            if job.dry_run {
                tr("Sync preview")
            } else {
                tr("Current sync")
            },
        ))
        .child(note(gpui::text!(message(
            if job.progress.photos_failed == 1 {
                "{} · {} filtered · {} error"
            } else {
                "{} · {} filtered · {} errors"
            },
            &[
                &phase,
                &job.progress.photos_rejected,
                &job.progress.photos_failed
            ]
        ))))
}

fn local_db_stamp(raw: &str) -> String {
    parse_stored_datetime(raw)
        .and_then(w2g_core::datetime::ArchiveTimestamp::in_local_zone)
        .map_or_else(
            || raw.to_owned(),
            w2g_core::datetime::ArchiveTimestamp::minute_label,
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "gpui-ui-test")]
    use gpui::px;
    use w2g_core::models::PhotoStatus;
    use w2g_db::{PhotoRecord, SyncDatabase};

    fn seed_failed_photo(path: &Path) {
        let db = SyncDatabase::open(path).unwrap();
        let mut failed = PhotoRecord::new("fixture-photo", "fixture-post", PhotoStatus::Failed);
        failed.last_error = Some("HTTP 503: Unavailable".into());
        db.photos
            .record_batch_sync("fixture-user", 1, &["fixture-post"], &[failed], None, &[])
            .unwrap();
        db.close();
    }

    #[test]
    fn issues_reader_never_creates_a_database_and_returns_existing_failures() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("issues.sqlite3");
        let missing = IssuesReport::read(&path).unwrap();
        assert!(missing.failures.is_none());
        assert!(!path.exists());

        seed_failed_photo(&path);
        let report = IssuesReport::read(&path).unwrap();
        let failures = report.failures.unwrap();
        assert_eq!((failures.dead_total, failures.retrying_total), (1, 0));
        assert_eq!(failures.classes.first().unwrap().class, "http 503");
        let example = failures.classes.first().unwrap().examples.first().unwrap();
        assert!(matches!(
            failure_example_route(example),
            StudioRoute::OpenPhoto { uid, pid } if uid == "fixture-user" && pid == "fixture-photo"
        ));
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn issue_disclosure_reverses_without_jumping_and_reduces_to_no_frames(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui_tests::{runtime, tick};
        let home = tempfile::tempdir().unwrap();
        let runtime = runtime(home.path());
        seed_failed_photo(runtime.db_path());
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| IssuesPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.run_until_parked();
        tick(cx, 550);
        let height = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds("issue-category-http 503")
                .unwrap()
                .size
                .height
        };
        let click = |cx: &mut gpui::VisualTestContext| {
            let trigger = cx.debug_bounds("issue-group-http 503").unwrap();
            cx.simulate_click(trigger.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let retry = "retry-failed-fixture-user-fixture-photo";
        let closed = height(cx);
        assert!(cx.debug_bounds(retry).is_none());
        click(cx);
        let first = cx.debug_bounds(retry).expect("first-frame action geometry");
        assert!(tick(cx, 50) > 0);
        let opening = height(cx);
        assert!(opening > closed);
        click(cx);
        assert_eq!(height(cx), opening);
        assert!(tick(cx, 60) > 0);
        let closing = height(cx);
        assert!(closing > closed && closing < opening);
        click(cx);
        assert_eq!(height(cx), closing);
        assert!(tick(cx, 600) > 0);
        let open = height(cx);
        assert!(open > opening);
        assert_eq!(cx.debug_bounds(retry).unwrap().left(), first.left());
        assert_eq!(tick(cx, 500), 0);
        click(cx);
        assert!(tick(cx, 600) > 0);
        assert_eq!(height(cx), closed);
        assert!(cx.debug_bounds(retry).is_none());
        cx.update(|_, app| app.set_reduce_motion(true));
        cx.run_until_parked();
        click(cx);
        assert_eq!(height(cx), open);
        assert_eq!(tick(cx, 500), 0);
        click(cx);
        assert!(cx.debug_bounds(retry).is_none());
        assert_eq!(tick(cx, 500), 0);
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn issue_disclosure_skips_actions_as_soon_as_it_closes(cx: &mut gpui::TestAppContext) {
        use crate::ui_tests::{runtime, tick};

        let home = tempfile::tempdir().unwrap();
        let runtime = runtime(home.path());
        seed_failed_photo(runtime.db_path());
        cx.update(gpui_component::init);
        let (root, cx) = cx.add_window_view(|window, cx| {
            let pane = cx.new(|cx| IssuesPane::new(runtime, window, cx));
            gpui_component::Root::new(pane, window, cx)
        });
        let pane = root
            .read_with(cx, |root, _| root.view().clone().downcast::<IssuesPane>())
            .unwrap();
        let mut routes = cx.events::<StudioRoute, _>(&pane);
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        tick(cx, 600);
        let enter = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
        };
        let button_count = |cx: &mut gpui::VisualTestContext| {
            let json = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
            let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
            tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .filter(|node| node["aria"]["role"] == "Button")
                .count()
        };
        let collapsed_buttons = button_count(cx);
        cx.simulate_keystrokes("tab");
        let heading = cx.update(|window, app| window.focused(app)).unwrap();
        enter(cx);
        tick(cx, 600);
        let open = cx
            .debug_bounds("issue-photo-fixture-user-fixture-photo")
            .unwrap();
        let retry = cx
            .debug_bounds("retry-failed-fixture-user-fixture-photo")
            .unwrap();
        assert_eq!(button_count(cx), collapsed_buttons + 2);
        cx.simulate_keystrokes("tab");
        enter(cx);
        assert!(matches!(
            routes.try_recv(),
            Ok(StudioRoute::OpenPhoto { .. })
        ));
        cx.simulate_keystrokes("tab");
        enter(cx);
        assert!(cx.pending_prompt().is_some());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        assert!(cx.update(|window, _| heading.is_focused(window)));

        // Only the heading remains in the Tab cycle, even before the first exit tick.
        enter(cx);
        cx.simulate_keystrokes("tab");
        assert!(cx.update(|window, _| heading.is_focused(window)));
        assert!(
            cx.debug_bounds("issue-details-fixture-user-fixture-photo")
                .is_some()
        );
        assert_eq!(button_count(cx), collapsed_buttons);
        enter(cx);
        assert!(pane.read_with(cx, |pane, _| pane.expanded_groups.contains("http 503")));

        // Close again and try both still-visible positions without advancing the clock.
        enter(cx);
        for button in [open, retry] {
            cx.simulate_click(button.center(), gpui::Modifiers::none());
        }
        assert!(routes.try_recv().unwrap_err().is_empty());
        assert!(cx.pending_prompt().is_none());
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn retry_emits_one_receipt_only_after_confirmation_and_database_result(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui_tests::{runtime, tick};
        use std::{cell::RefCell, rc::Rc};

        let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
        cx.update(gpui_component::init);
        for stale in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let runtime = runtime(home.path());
            let db_path = runtime.db_path().to_owned();
            seed_failed_photo(&db_path);
            let (pane, cx) = cx.add_window_view(|window, cx| {
                let mut style = w2g_studio_core::preferences::Style::current(cx);
                style.language = w2g_studio_core::preferences::Language::En;
                style.reduce_motion = true;
                w2g_studio_core::theme::update(cx, style, window.appearance());
                IssuesPane::new(runtime, window, cx)
            });
            let receipts = Rc::new(RefCell::new(Vec::new()));
            let received = Rc::clone(&receipts);
            let _subscription = cx.update(|_, app| {
                app.subscribe(&pane, move |_, event: &NoticeEvent, _| match event {
                    NoticeEvent::Show(
                        NoticeSource::Issues,
                        NoticeLevel::Success,
                        NoticeText::Label("Photo queued for the next sync."),
                    ) => received.borrow_mut().push(true),
                    NoticeEvent::Show(
                        NoticeSource::Issues,
                        NoticeLevel::Error,
                        NoticeText::Verbatim(error),
                    ) if error.contains("failure changed") => received.borrow_mut().push(false),
                    other => panic!("unexpected retry event: {other:?}"),
                })
            });
            cx.simulate_resize(gpui::size(px(1440.), px(900.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            tick(cx, 550);
            let group = cx.debug_bounds("issue-group-http 503").unwrap();
            cx.simulate_click(group.center(), gpui::Modifiers::none());
            tick(cx, 550);
            let button = cx
                .debug_bounds("retry-failed-fixture-user-fixture-photo")
                .unwrap();
            for answer in ["Cancel", "Queue retry"] {
                cx.simulate_click(button.center(), gpui::Modifiers::none());
                assert!(cx.pending_prompt().is_some());
                assert!(receipts.borrow().is_empty());
                if stale && answer == "Queue retry" {
                    // Another actor resolved this exact failure while confirmation was open.
                    let failures = IssuesReport::read(&db_path).unwrap().failures.unwrap();
                    let db = SyncDatabase::open(&db_path).unwrap();
                    db.photos
                        .retry_failed_photo(&failures.classes[0].examples[0])
                        .unwrap();
                    db.close();
                }
                cx.simulate_prompt_answer(answer);
                cx.run_until_parked();
            }
            assert_eq!(receipts.borrow().as_slice(), [!stale]);
            let refreshed = IssuesReport::read(&db_path).unwrap().failures.unwrap();
            assert_eq!(refreshed.dead_total, 0);
            let tree = cx.update(|window, app| {
                window.draw(app).clear(app);
                window.debug_a11y_tree_json().unwrap()
            });
            assert!(!tree.contains("Photo queued for the next sync."));
            assert!(!tree.contains("failure changed"));
        }
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test", feature = "studio-demo"))]
    #[gpui::test]
    fn issue_actions_share_the_example_row_until_the_pane_is_too_narrow(
        cx: &mut gpui::TestAppContext,
    ) {
        let home = tempfile::tempdir().unwrap();
        let runtime = DesktopRuntime::demo(home.path(), w2g_db::demo::Scenario::Errors);
        seed_failed_photo(runtime.db_path());
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| IssuesPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(1600.), px(900.)));
        cx.run_until_parked();
        let group = cx
            .debug_bounds("issue-group-http 503")
            .expect("failure group");
        assert!(group.size.width <= cx.update(|window, _| window.rem_size() * 68.));
        cx.simulate_click(group.center(), gpui::Modifiers::none());
        cx.run_until_parked();

        for width in [1600., 420.] {
            cx.update(|window, _| window.set_rem_size(px(18.)));
            cx.simulate_resize(gpui::size(px(width), px(900.)));
            cx.run_until_parked();
            let details = cx
                .debug_bounds("issue-details-fixture-user-fixture-photo")
                .expect("metadata and source error");
            let open = cx
                .debug_bounds("issue-photo-fixture-user-fixture-photo")
                .expect("Open photo");
            let retry = cx
                .debug_bounds("retry-failed-fixture-user-fixture-photo")
                .expect("Retry");
            assert!(open.right() < retry.left() && retry.right() <= px(width));
            assert_eq!(open.top(), retry.top());
            if width > 420. {
                assert!(details.right() < open.left() && open.top() < details.bottom());
            } else {
                assert!(open.top() >= details.bottom());
            }
        }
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
        pane.update(cx, |pane, cx| {
            pane.report = None;
            pane.task = Some(cx.spawn(async |_, _| std::future::pending().await));
            cx.notify();
        });
        render(cx);
        assert!(cx.debug_bounds("issues-failures-loading").is_some());

        // A later refresh must leave the last report in place, including an empty one.
        pane.update(cx, |pane, cx| {
            pane.report = Some(IssuesReport::default());
            cx.notify();
        });
        render(cx);
        assert!(cx.debug_bounds("issues-failures-loading").is_none());

        pane.update(cx, |pane, cx| {
            pane.report = None;
            pane.error = Some("offline fixture error".to_owned());
            cx.notify();
        });
        render(cx);
        assert!(cx.debug_bounds("issues-failures-loading").is_none());
        assert!(!db_path.exists());
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn live_sync_banner_updates_with_active_job_phase(cx: &mut gpui::TestAppContext) {
        use std::sync::Arc;
        use w2g_core::credentials::MemoryCredentialStore;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let runtime = DesktopRuntime::with_credential_store(
            home.to_owned(),
            home.join("config.toml"),
            home.join("issues.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| IssuesPane::new(runtime, window, cx));
        cx.simulate_resize(gpui::size(px(1364.), px(820.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();

        let active = ActiveJobDto {
            id: 1,
            run_id: None,
            kind: JobKind::Sync,
            scope: None,
            started_at: String::new(),
            stop_requested: false,
            dry_run: false,
            progress: w2g_desktop::types::JobProgressDto {
                phase: w2g_desktop::types::JobPhase::Uploading,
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
    fn corrupt_file_surfaces_read_error_instead_of_empty_issues() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("broken.sqlite3");
        std::fs::write(&path, "not SQLite").unwrap();
        assert!(IssuesReport::read(&path).is_err());
    }
}
