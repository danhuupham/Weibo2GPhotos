use super::maintenance::CoverJobScope;
use super::maintenance_cleanup::cleanup_result;
use crate::jobs::{DesktopJobError, JobCompletion, JobRunner};
use crate::types::{JobOutcomeCounts, JobOutcomeKind, JobPhase, JobProgressDto, JobText};
use std::sync::{Arc, Mutex};
use w2g_core::shutdown::GracefulShutdown;
use w2g_sync::maint::set_covers::{
    SetCoversSummary, set_covers_with_stop_and_progress, set_exact_covers_with_client_and_progress,
};
use w2g_sync::maint::set_sort_order::{SetSortOrderSummary, set_sort_order_with_stop};

impl JobRunner {
    pub(super) fn run_set_covers_job(
        &self,
        scope: &CoverJobScope,
        dry_run: bool,
        force: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SetCovers,
            "Applying selected album covers...",
        );
        let gp_auth_data = self.load_gp_auth_if_live(dry_run)?;
        let progress_report = {
            let progress = Arc::clone(progress);
            let notify_ui = Arc::clone(&self.notify_ui);
            move |done: usize, total: usize, album_title: &str| {
                let mut dto = w2g_core::lock_mutex(&progress);
                dto.phase = JobPhase::SetCovers;
                dto.set_text(JobText::new(
                    "Applying covers ({}/{}): {}",
                    [done.to_string(), total.to_string(), album_title.to_owned()],
                ));
                drop(dto);
                notify_ui();
            }
        };
        let summary = match scope {
            CoverJobScope::Legacy(album) => set_covers_with_stop_and_progress(
                &gp_auth_data,
                &self.db_path,
                album.as_slice(),
                dry_run,
                Some(&shutdown.stop_event),
                force,
                Some(&progress_report),
            ),
            CoverJobScope::Exact(scope) => set_exact_covers_with_client_and_progress(
                &self.db_path,
                scope,
                dry_run,
                None,
                &gp_auth_data,
                true,
                Some(&shutdown.stop_event),
                force,
                Some(&progress_report),
            ),
        }?;
        Self::cover_job_result(&summary, dry_run)
    }

    pub(super) fn cover_job_result(
        summary: &SetCoversSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        let failed = summary.failed.len() + summary.unresolved.len();
        let counts = JobOutcomeCounts {
            processed: (!dry_run).then_some(summary.applied.len() as u64),
            skipped: Some(summary.skipped.len() as u64),
            failed: (!summary.no_matching_albums).then_some(failed as u64),
            ..Default::default()
        };
        let kind = if summary.no_matching_albums {
            JobOutcomeKind::MissingSource
        } else if summary.has_failures() && dry_run {
            JobOutcomeKind::ScanIncomplete
        } else if summary.has_failures() {
            JobOutcomeKind::ApplyIncomplete
        } else {
            JobOutcomeKind::Completed
        };
        let message = if summary.no_matching_albums {
            "No matching albums were available for the cover update.".into()
        } else if dry_run {
            JobText::new(
                "[dry-run] Validated {} album cover(s); {} not resolved.",
                [summary.planned.len().to_string(), failed.to_string()],
            )
        } else {
            JobText::new(
                "Applied {} album cover(s); {} skipped, {} failed or unresolved.",
                [
                    summary.applied.len().to_string(),
                    summary.skipped.len().to_string(),
                    failed.to_string(),
                ],
            )
        };
        cleanup_result(message, kind, counts)
    }

    pub(super) fn run_set_sort_order_job(
        &self,
        album: Option<&String>,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SetSortOrder,
            "Setting albums to Newest first...",
        );
        let gp_auth_data = self.load_gp_auth_if_live(dry_run)?;
        let albums: Vec<String> = album.cloned().into_iter().collect();
        let summary = set_sort_order_with_stop(
            &gp_auth_data,
            &self.db_path,
            &albums,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Self::sort_order_job_result(&summary, dry_run)
    }

    pub(super) fn sort_order_job_result(
        summary: &SetSortOrderSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        let failed = summary.failed.len() + summary.missing_album_ids.len();
        let counts = JobOutcomeCounts {
            processed: (!dry_run).then_some(summary.updated.len() as u64),
            failed: Some(failed as u64),
            ..Default::default()
        };
        let kind = if summary.targets.is_empty() && !summary.missing_album_ids.is_empty() {
            JobOutcomeKind::MissingSource
        } else if summary.has_failures() && dry_run {
            JobOutcomeKind::ScanIncomplete
        } else if summary.has_failures() {
            JobOutcomeKind::ApplyIncomplete
        } else {
            JobOutcomeKind::Completed
        };
        let mut message = if dry_run {
            JobText::new(
                "[dry-run] Validated sort order for {} album(s)",
                [summary.targets.len().to_string()],
            )
        } else {
            JobText::new(
                "Updated sort order for {} of {} album(s)",
                [
                    summary.updated.len().to_string(),
                    summary.targets.len().to_string(),
                ],
            )
        };
        if failed > 0 {
            message = JobText::compose(
                "{}; {}",
                [
                    message,
                    JobText::new("{} missing or failed.", [failed.to_string()]),
                ],
            );
        }
        cleanup_result(message, kind, counts)
    }
}
