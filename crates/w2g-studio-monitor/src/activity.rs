//! Shared job-activity and outcome row presentation for Dashboard, History, and the Activity sheet.

use gpui::{Div, div, prelude::*};
use gpui_component::{ActiveTheme, h_flex, v_flex};
use w2g_desktop::types::{ActiveJobDto, JobKind, JobOutcomeKind, JobText, LastJobOutcomeDto};
use w2g_studio_core::diagnostics::known_counts;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion;

use crate::dashboard::job_phase;

/// Render one active sync or maintenance job row.
#[must_use]
pub fn active_job_row(job: &ActiveJobDto, cx: &gpui::App) -> gpui::Stateful<Div> {
    let p = &job.progress;
    let heading = format!(
        "{} · {}{}",
        tr(job.kind.display_label()),
        job_phase(job),
        if job.dry_run { tr(" · Preview") } else { "" },
    );
    v_flex()
        .id(("activity-job", job.id))
        .gap_1()
        .child(
            h_flex()
                .gap_1p5()
                .when(!cx.reduce_motion(), |row| {
                    row.child(motion::live_pulse_dot(
                        ("activity-job-pulse", job.id),
                        true,
                        cx.theme().primary,
                        cx,
                    ))
                })
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(gpui::Text::new("phase".into(), heading.into())),
        )
        .when_some(job.scope.as_deref(), |row, scope| {
            row.child(scope_label(scope))
        })
        .when_some(
            p.album
                .as_ref()
                .filter(|album| job.scope.as_ref() != Some(*album)),
            |row, album| {
                row.child(gpui::Text::new(
                    "album".into(),
                    message("Album: {}", &[album]).into(),
                ))
            },
        )
        .when_some(p.uid.as_ref(), |row, uid| {
            row.child(message("Weibo UID: {}", &[uid]))
        })
        .when(!p.message.is_empty(), |row| {
            row.child(gpui::Text::new(
                "progress-message".into(),
                local_job_text(&p.message, p.local_text.as_ref()).into(),
            ))
        })
        .when(job.kind == JobKind::Sync, |row| {
            row.child(message(
                "Rejected {} · Failed {}",
                &[&p.photos_rejected, &p.photos_failed],
            ))
        })
}

fn local_job_text(raw: &str, text: Option<&JobText>) -> String {
    text.map_or_else(|| raw.to_owned(), |text| text.render(tr))
}

fn scope_label(scope: &str) -> gpui::Text {
    gpui::Text::new("scope".into(), message("Scope: {}", &[&scope]).into())
}

/// Map a typed job outcome kind to its localized label and semantic color.
#[must_use]
pub fn outcome_presentation(kind: JobOutcomeKind, cx: &gpui::App) -> (&'static str, gpui::Hsla) {
    match kind {
        JobOutcomeKind::Completed => (tr("Completed"), cx.theme().success),
        JobOutcomeKind::CompletedWithPhotoFailures => {
            (tr("Completed with failed photos"), cx.theme().warning)
        }
        JobOutcomeKind::NoMatches => (tr("No matches"), cx.theme().success),
        JobOutcomeKind::Interrupted => (tr("Interrupted"), cx.theme().warning),
        JobOutcomeKind::Cancelled => (tr("Canceled"), cx.theme().muted_foreground),
        JobOutcomeKind::LoginRequired => (tr("Sign-in required"), cx.theme().warning),
        JobOutcomeKind::MissingSource => (tr("Source not found"), cx.theme().warning),
        JobOutcomeKind::NoEligibleSource => (tr("No eligible source"), cx.theme().warning),
        JobOutcomeKind::RateLimited => (tr("Rate limit reached"), cx.theme().warning),
        JobOutcomeKind::ScanIncomplete => (tr("Scan incomplete"), cx.theme().warning),
        JobOutcomeKind::ApplyIncomplete => (tr("Changes not fully applied"), cx.theme().warning),
        JobOutcomeKind::Failed => (tr("Failed"), cx.theme().danger),
    }
}

/// Render the most recent completed job outcome row.
#[must_use]
pub fn last_job_row(last: &LastJobOutcomeDto, cx: &gpui::App) -> gpui::Stateful<Div> {
    let (label, color) = outcome_presentation(last.outcome_kind(), cx);
    let counts = last
        .details
        .iter()
        .flat_map(|details| known_counts(&details.counts))
        .map(|(_, key, value)| message(key, &[&value]))
        .collect::<Vec<_>>()
        .join(" · ");
    v_flex()
        .id("activity-last-job")
        .debug_selector(|| "activity-last-job".into())
        .gap_1()
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(color)
                .child(gpui::Text::new(
                    "result".into(),
                    message(
                        "Last job · {} · {}",
                        &[&tr(last.kind.display_label()), &label],
                    )
                    .into(),
                )),
        )
        .when_some(last.scope.as_deref(), |row, scope| {
            row.child(scope_label(scope))
        })
        .when(!last.summary.trim().is_empty(), |row| {
            row.child(gpui::Text::new(
                "summary".into(),
                local_job_text(&last.summary, last.local_summary.as_deref()).into(),
            ))
        })
        .when(!counts.is_empty(), |row| {
            row.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(gpui::Text::new("counts".into(), counts.into())),
            )
        })
        .when_some(
            last.error
                .as_deref()
                .filter(|error| !error.trim().is_empty() && *error != last.summary),
            |row, error| {
                row.child(
                    div()
                        .id("activity-last-error")
                        .debug_selector(|| "activity-last-error".to_owned())
                        .child(gpui::Text::new("detail".into(), error.to_owned().into())),
                )
            },
        )
}
