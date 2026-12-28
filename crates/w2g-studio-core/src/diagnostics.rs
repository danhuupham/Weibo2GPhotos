//! Privacy-safe Studio diagnostics report shared by Activity and Settings.

use crate::locale::tr;
use gpui::{ClipboardItem, InteractiveElement as _};
use gpui_component::{IconName, button::Button};
use w2g_desktop::types::{AppStateDto, JobKind, JobOutcomeCounts};

/// User-facing disclosure explaining what the diagnostics clipboard copy contains.
pub const DIAGNOSTICS_DISCLOSURE: &str = "Includes version, connection states, job phase and counts. Excludes names, paths, IDs and raw errors.";

#[must_use]
pub fn copy_diagnostics_button(id: &'static str) -> Button {
    Button::new(id)
        .icon(IconName::Copy)
        .label(tr("Copy diagnostics"))
        .debug_selector(move || id.to_owned())
}

/// Iterate over non-`None` job outcome counts with `(field_name, template, value)`.
pub fn known_counts(
    counts: &JobOutcomeCounts,
) -> impl Iterator<Item = (&'static str, &'static str, u64)> {
    // Unknown counts must not look like successful zeros, in the UI or in a report.
    [
        ("processed", "Processed: {}", counts.processed),
        ("skipped", "Skipped: {}", counts.skipped),
        ("failed", "Failed: {}", counts.failed),
        ("matched", "Matched: {}", counts.matched),
        ("remaining", "Remaining: {}", counts.remaining),
    ]
    .into_iter()
    .filter_map(|(name, label, value)| Some((name, label, value?)))
}

/// Format a clipboard payload containing typed Studio diagnostics without private data.
#[must_use]
pub fn diagnostics_clipboard(app: &AppStateDto) -> ClipboardItem {
    ClipboardItem::new_string(diagnostics(app))
}

/// Build the plain-text typed Studio diagnostics report.
#[must_use]
pub fn diagnostics(app: &AppStateDto) -> String {
    // Use only typed fields. Provider errors and progress messages can contain private data.
    let mut lines = vec![format!(
        "Studio {} · {}\nWeibo {:?} · Google Photos {:?}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        app.auth.weibo_status,
        app.auth.gp_auth_status
    )];
    for job in app.activity_jobs() {
        let p = &job.progress;
        let line = format!(
            "{} · {} · preview={} · stopping={}",
            job.kind.display_label(),
            p.phase,
            job.dry_run,
            job.stop_requested,
        );
        lines.push(if job.kind == JobKind::Sync {
            format!(
                "{line} · rejected={} · failed={}",
                p.photos_rejected, p.photos_failed
            )
        } else {
            line
        });
    }
    if let Some(last) = &app.last_outcome {
        let mut fields = vec![format!(
            "Last {} · outcome={} · job-level error={}",
            last.kind.display_label(),
            last.outcome_kind().as_str(),
            last.is_failure(),
        )];
        if let Some(details) = &last.details {
            if let Some(phase) = details.phase {
                fields.push(format!("stage={phase}"));
            }
            fields.extend(
                known_counts(&details.counts).map(|(name, _, value)| format!("{name}={value}")),
            );
        }
        lines.push(fields.join(" · "));
    }
    lines.join("\n")
}
