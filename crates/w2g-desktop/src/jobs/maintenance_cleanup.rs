use crate::jobs::{DesktopJobError, JobCompletion, JobRunner};
use crate::types::{
    ActionRespDto, BackendError, JobKind, JobOutcomeCounts, JobOutcomeKind, JobPhase,
    JobProgressDto, JobText,
};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use w2g_core::config_profiles::{ScheduledCleanup, SearchTrashConfig};
use w2g_core::shutdown::GracefulShutdown;
use w2g_sync::maint::search_trash::{
    ArchiveTrashSummary, AutoTrashSummary, RestoreReport, SearchArchiveSummary, SearchScanStatus,
    SearchSourceStatus, SearchSourceSummary, SearchTrashProgress, SearchTrashSummary,
    archive_to_trash_pass, auto_trash_pass_with_progress, restore_trash_report,
    search_and_archive_pass, search_and_trash_pass_with_progress,
};

pub(super) fn no_mutation_text(
    status: SearchScanStatus,
    observed: usize,
    unavailable: &[String],
) -> JobText {
    let mut text = JobText::compose(
        "{}; {}",
        [
            status.description().into(),
            JobText::new(
                "no search-driven changes were made. {} matches observed in scanned sources.",
                [observed.to_string()],
            ),
        ],
    );
    if !unavailable.is_empty() {
        text = JobText::compose(
            "{} {}",
            [
                text,
                JobText::new("Unavailable: {}.", [unavailable.join(", ")]),
            ],
        );
    }
    if matches!(
        status,
        SearchScanStatus::Deferred | SearchScanStatus::Partial
    ) {
        text = JobText::compose(
            "{} {}",
            [
                text,
                JobText::from(
                    "Retry once quota is available. If it keeps happening, configure fewer sources or evaluate them separately.",
                ),
            ],
        );
    }
    text
}

pub(super) fn cleanup_result(
    message: JobText,
    kind: JobOutcomeKind,
    counts: JobOutcomeCounts,
) -> Result<JobCompletion, DesktopJobError> {
    match kind {
        JobOutcomeKind::Completed
        | JobOutcomeKind::NoMatches
        | JobOutcomeKind::NoEligibleSource => Ok(JobCompletion::with_text(message, kind, counts)),
        _ => Err(DesktopJobError::outcome(message, kind, counts)),
    }
}

fn cleanup_counts(
    applied_live: bool,
    applied: usize,
    matched: usize,
    skipped: Option<usize>,
    failed: usize,
    remaining: Option<NonZeroUsize>,
) -> JobOutcomeCounts {
    JobOutcomeCounts {
        processed: applied_live.then_some(applied as u64),
        skipped: skipped.map(|count| count as u64),
        failed: applied_live.then_some(failed as u64),
        matched: Some(matched as u64),
        remaining: remaining.map(|count| count.get() as u64),
    }
}

const fn search_outcome_kind(
    status: SearchScanStatus,
    sources_checked: usize,
    matched: usize,
    failed: usize,
    remaining: Option<NonZeroUsize>,
) -> JobOutcomeKind {
    if failed > 0 || remaining.is_some() {
        return JobOutcomeKind::ApplyIncomplete;
    }
    match status {
        SearchScanStatus::Stopped => JobOutcomeKind::Cancelled,
        SearchScanStatus::Deferred | SearchScanStatus::Partial => JobOutcomeKind::RateLimited,
        SearchScanStatus::Unavailable => JobOutcomeKind::MissingSource,
        SearchScanStatus::Stalled => JobOutcomeKind::ScanIncomplete,
        SearchScanStatus::Complete if matched > 0 => JobOutcomeKind::Completed,
        SearchScanStatus::Complete if sources_checked == 0 => JobOutcomeKind::NoEligibleSource,
        SearchScanStatus::Complete => JobOutcomeKind::NoMatches,
    }
}

const fn search_trash_kind(sum: &SearchTrashSummary) -> JobOutcomeKind {
    search_outcome_kind(
        sum.status,
        sum.sources_checked,
        sum.matched,
        sum.failed,
        sum.not_completed,
    )
}

const fn archive_trash_kind(sum: &ArchiveTrashSummary) -> JobOutcomeKind {
    if sum.scan_stopped {
        JobOutcomeKind::Cancelled
    } else if sum.has_failures() {
        JobOutcomeKind::ApplyIncomplete
    } else if sum.matched_uploaded == 0 {
        JobOutcomeKind::NoMatches
    } else {
        JobOutcomeKind::Completed
    }
}

const fn scheduled_both_kind(
    search: JobOutcomeKind,
    archive: JobOutcomeKind,
    applied: bool,
) -> JobOutcomeKind {
    use JobOutcomeKind::{ApplyIncomplete, Cancelled, Completed, NoEligibleSource, NoMatches};
    match (search, archive) {
        (ApplyIncomplete, _) | (_, ApplyIncomplete) => ApplyIncomplete,
        (Completed, Completed | NoMatches) | (NoMatches, Completed) => Completed,
        (NoMatches, NoMatches) => NoMatches,
        (NoEligibleSource, NoMatches) => NoEligibleSource,
        _ if applied => ApplyIncomplete,
        (Cancelled | NoMatches | NoEligibleSource, Cancelled) => Cancelled,
        (Completed, Cancelled) | (Cancelled, Completed | NoMatches) => {
            JobOutcomeKind::ScanIncomplete
        }
        _ => search,
    }
}

fn search_scan_summary(
    mut text: JobText,
    status: SearchScanStatus,
    unavailable: &[String],
    capped: &[String],
    completed_sources: usize,
    sources_checked: usize,
) -> JobText {
    if sources_checked > 0 {
        text = JobText::compose(
            "{} · {}",
            [
                text,
                JobText::new(
                    "Sources completed: {} of {} checked",
                    [completed_sources.to_string(), sources_checked.to_string()],
                ),
            ],
        );
    }
    // A blocked receipt already explains why nothing changed and names unavailable sources.
    let can_apply = status.can_apply(completed_sources);
    if can_apply && !status.is_complete() {
        text = JobText::compose("{} · {}", [text, status.description().into()]);
    }
    if can_apply && !unavailable.is_empty() {
        text = JobText::compose(
            "{} {}",
            [
                text,
                JobText::new("Unavailable: {}.", [unavailable.join(", ")]),
            ],
        );
    }
    if !capped.is_empty() {
        text = JobText::compose(
            "{} · {}",
            [
                text,
                JobText::new("Reached the page limit for {}", [capped.join(", ")]),
            ],
        );
    }
    text
}

fn with_source_details(
    text: JobText,
    results: &[SearchSourceSummary],
    dry_run: bool,
    archive: bool,
) -> JobText {
    if results.is_empty() {
        return text;
    }
    let mut lines = Vec::with_capacity(results.len() + 2);
    lines.push(text);
    lines.extend(results.iter().map(|source| {
        let title = JobText::compose(
            "{} {}",
            [
                source.kind_label().into(),
                // Literal source labels are data, including braces or newlines.
                JobText::new("{}", [format!("{:?}", source.label)]),
            ],
        );
        let state: JobText = source.status.description().into();
        if !matches!(
            source.status,
            SearchSourceStatus::ObservedOnly | SearchSourceStatus::Planned
        ) {
            return JobText::compose("{}: {}", [title, state]);
        }
        let counts = JobText::new(
            "Found {} · Uploaded {} · Eligible {} · Skipped {}",
            [
                source.found,
                source.uploaded,
                source.eligible,
                source.found - source.eligible,
            ]
            .map(|count| count.to_string()),
        );
        let reasons = JobText::new(
            "({} not uploaded, {} album-filtered, {} already archived)",
            [
                source.found - source.uploaded,
                source.excluded,
                source.already_archived,
            ]
            .map(|count| count.to_string()),
        );
        let counts = if source.found == source.eligible {
            counts
        } else {
            JobText::compose("{} {}", [counts, reasons])
        };
        let outcome = if source.status == SearchSourceStatus::ObservedOnly {
            state
        } else if dry_run {
            "Preview only; no changes made".into()
        } else {
            JobText::new(
                if archive {
                    "Archived {} · Failed {} · Not completed {}"
                } else {
                    "Trashed {} · Failed {} · Not completed {}"
                },
                [source.applied, source.failed, source.not_completed]
                    .map(|count| count.to_string()),
            )
        };
        JobText::compose("{}: {} · {}", [title, counts, outcome])
    }));
    if results.len() > 1 {
        lines.push("Source counts may overlap; totals count each photo once.".into());
    }
    JobText::lines(lines)
}

pub(super) fn search_trash_summary(sum: &SearchTrashSummary, dry_run: bool) -> JobText {
    let text = if !sum.status.can_apply(sum.completed_sources) {
        no_mutation_text(sum.status, sum.matched, &sum.unavailable_collections)
    } else if let Some(remaining) = sum.not_completed {
        JobText::new(
            "Search apply stopped: {} trashed, {} failed, {} not completed.",
            [
                sum.trashed.to_string(),
                sum.failed.to_string(),
                remaining.to_string(),
            ],
        )
    } else if sum.has_failures() {
        JobText::new(
            "Search-and-trash completed with failures: {} trashed, {} failed (of {} matched)",
            [
                sum.trashed.to_string(),
                sum.failed.to_string(),
                sum.matched.to_string(),
            ],
        )
    } else if sum.sources_checked == 0 && sum.matched == 0 {
        "No eligible search source was checked.".into()
    } else if dry_run {
        JobText::new("[dry-run] Matches: {}", [sum.matched.to_string()])
    } else {
        JobText::new(
            "Trashed {} of {} matched item(s)",
            [sum.trashed.to_string(), sum.matched.to_string()],
        )
    };
    let text = search_scan_summary(
        text,
        sum.status,
        &sum.unavailable_collections,
        &sum.capped_collections,
        sum.completed_sources,
        sum.sources_checked,
    );
    with_source_details(text, &sum.source_results, dry_run, false)
}

pub(super) fn search_archive_summary(sum: &SearchArchiveSummary, dry_run: bool) -> JobText {
    if !sum.status.can_apply(sum.completed_sources) {
        let text = no_mutation_text(sum.status, sum.matched, &sum.unavailable_collections);
        return with_source_details(text, &sum.source_results, dry_run, true);
    }
    let text = if let Some(remaining) = sum.not_completed {
        JobText::new(
            "Search apply stopped: {} archived, {} failed, {} not completed.",
            [
                sum.archived.to_string(),
                sum.failed.to_string(),
                remaining.to_string(),
            ],
        )
    } else if sum.has_failures() {
        JobText::new(
            "Search-and-archive completed with failures: {} archived, {} failed (of {} matched)",
            [
                sum.archived.to_string(),
                sum.failed.to_string(),
                sum.matched.to_string(),
            ],
        )
    } else if sum.sources_checked == 0 && sum.matched == 0 {
        "No eligible search source was checked.".into()
    } else if dry_run {
        JobText::new(
            "[dry-run] Unarchived matches: {}",
            [sum.matched.to_string()],
        )
    } else {
        JobText::new(
            "Archived {} of {} matched item(s)",
            [sum.archived.to_string(), sum.matched.to_string()],
        )
    };
    let text = search_scan_summary(
        text,
        sum.status,
        &sum.unavailable_collections,
        &sum.capped_collections,
        sum.completed_sources,
        sum.sources_checked,
    );
    with_source_details(text, &sum.source_results, dry_run, true)
}

fn archive_trash_summary(sum: &ArchiveTrashSummary, dry_run: bool) -> JobText {
    if sum.scan_stopped {
        return ArchiveTrashSummary::SCAN_STOPPED_MESSAGE.into();
    }
    let text = if let Some(remaining) = sum.not_completed {
        JobText::new(
            "Archive apply stopped: {} of {} trashed, {} failed, {} not completed.",
            [
                sum.trashed.to_string(),
                sum.matched_uploaded.to_string(),
                sum.failed.to_string(),
                remaining.to_string(),
            ],
        )
    } else if sum.has_failures() {
        JobText::new(
            "Archive-to-trash completed with failures: {} trashed, {} failed (of {} uploaded Archive items)",
            [
                sum.trashed.to_string(),
                sum.failed.to_string(),
                sum.matched_uploaded.to_string(),
            ],
        )
    } else if dry_run {
        JobText::new(
            "[dry-run] Would trash {} uploaded item(s) from {} Archive item(s)",
            [
                sum.matched_uploaded.to_string(),
                sum.archived_remote.to_string(),
            ],
        )
    } else {
        JobText::new(
            "Trashed {} of {} uploaded Archive item(s) ({} listed in Google Photos Archive)",
            [
                sum.trashed.to_string(),
                sum.matched_uploaded.to_string(),
                sum.archived_remote.to_string(),
            ],
        )
    };
    let mut lines = vec![text];
    if sum.skipped_untracked + sum.skipped_not_uploaded + sum.skipped_local_trashed > 0 {
        lines.push(JobText::new(
            "Archive skipped: {} with no matching local key · {} not uploaded · {} already marked trashed locally",
            [sum.skipped_untracked, sum.skipped_not_uploaded, sum.skipped_local_trashed]
                .map(|count| count.to_string()),
        ));
    }
    if sum.explicitly_unarchived_rows > 0 {
        lines.push(JobText::new(
            "Archive listing returned {} rows explicitly not archived; ignored.",
            [sum.explicitly_unarchived_rows.to_string()],
        ));
    }
    JobText::lines(lines)
}

fn cleanup_scope_changed(next: String) -> JobText {
    let text = JobText::new(
        "Scheduled cleanup skipped: the saved scope changed while waiting. Next scheduled time: {}.",
        [next],
    );
    w2g_core::logging::log_warn(
        "desktop.scheduler",
        Some("scheduler_cleanup_scope_changed"),
        &[],
        &text.english(),
    );
    text
}

impl JobRunner {
    pub(crate) fn skip_scheduled_cleanup(&self, mode: ScheduledCleanup, next: String) {
        let kind = if mode.includes_search() {
            JobKind::SearchAndTrash
        } else {
            JobKind::ArchiveToTrash
        };
        self.record_skipped_cleanup(kind, cleanup_scope_changed(next));
    }

    pub(crate) fn start_auto_trash(
        self: &Arc<Self>,
        expected: SearchTrashConfig,
        next: String,
    ) -> Result<(), BackendError> {
        let current = self.config.load_validated_cleanup()?;
        if !Self::same_cleanup_scope(&expected, &current) {
            self.skip_scheduled_cleanup(
                expected
                    .effective_scheduled_cleanup()
                    .unwrap_or(expected.scheduled_cleanup),
                next,
            );
            // Scope changes consume the occurrence; only real lane conflicts may requeue it.
            return Ok(());
        }
        self.start_guarded_gphotos_job(
            JobKind::SearchAndTrash,
            move |runner, shutdown, progress| {
                runner.run_auto_trash_job(shutdown, progress, &expected, Some(next))
            },
        )
        .map(drop)
    }

    pub(crate) fn start_confirmed_cleanup(
        self: &Arc<Self>,
        expected: SearchTrashConfig,
    ) -> Result<ActionRespDto, BackendError> {
        self.start_guarded_gphotos_job(
            JobKind::SearchAndTrash,
            move |runner, shutdown, progress| {
                runner.run_auto_trash_job(shutdown, progress, &expected, None)
            },
        )
    }

    pub(crate) fn same_cleanup_scope(
        expected: &SearchTrashConfig,
        current: &SearchTrashConfig,
    ) -> bool {
        // IndexMap equality ignores order, but search order changes RPC priority.
        expected == current && expected.keywords.iter().eq(current.keywords.iter())
    }

    fn search_progress<'a>(
        &'a self,
        progress: &'a Arc<Mutex<JobProgressDto>>,
        phase: JobPhase,
    ) -> impl FnMut(SearchTrashProgress) + 'a {
        let mut scanning = false;
        move |event| {
            let text = match event {
                // The number of pages is a quota diagnostic, not a photo
                // count or a progress denominator.
                SearchTrashProgress::PageRead if scanning => return,
                SearchTrashProgress::PageRead => {
                    scanning = true;
                    "Searching Google Photos matches...".into()
                }
                SearchTrashProgress::Applying {
                    matched,
                    trashed,
                    failed,
                } => JobText::new(
                    "Matched: {} · Trashed: {} · Failed: {}",
                    [matched.to_string(), trashed.to_string(), failed.to_string()],
                ),
                SearchTrashProgress::CheckingArchive => {
                    "Listing Google Photos Archive items to trash...".into()
                }
            };
            self.set_job_progress(progress, phase, text);
        }
    }

    fn run_auto_trash_job(
        &self,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
        expected: &SearchTrashConfig,
        next_scheduled: Option<String>,
    ) -> Result<JobCompletion, DesktopJobError> {
        let settings = self
            .config
            .load_runtime_settings(None, None, None, false, true)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        if !Self::same_cleanup_scope(expected, &settings.search_trash) {
            if let Some(next) = next_scheduled {
                return cleanup_result(
                    cleanup_scope_changed(next),
                    JobOutcomeKind::Cancelled,
                    JobOutcomeCounts::default(),
                );
            }
            return Err(DesktopJobError::Settings(
                crate::runtime::CLEANUP_SCOPE_CHANGED.into(),
            ));
        }
        let Some(mode) = settings.search_trash.effective_scheduled_cleanup() else {
            return Ok(JobCompletion::with_text(
                "Scheduled cleanup skipped: no authorized scope.".into(),
                JobOutcomeKind::NoEligibleSource,
                JobOutcomeCounts::default(),
            ));
        };
        let phase = if mode.includes_search() {
            JobPhase::SearchAndTrash
        } else {
            JobPhase::ArchiveToTrash
        };
        self.set_job_progress(progress, phase, "Running authorized scheduled cleanup...");
        let sum = auto_trash_pass_with_progress(
            &settings,
            &self.db_path,
            None,
            Some(&shutdown.stop_event),
            true,
            &mut self.search_progress(progress, phase),
        )?;
        Self::auto_trash_job_result(&sum, mode)
    }

    pub(super) fn auto_trash_job_result(
        sum: &AutoTrashSummary,
        mode: ScheduledCleanup,
    ) -> Result<JobCompletion, DesktopJobError> {
        let search = &sum.search;
        let archive = &sum.archive;
        match mode {
            ScheduledCleanup::SearchAndTrash => Self::search_trash_job_result(search, false),
            ScheduledCleanup::ArchiveToTrash => Self::archive_trash_job_result(archive, false),
            ScheduledCleanup::Both => {
                let search_kind = search_trash_kind(search);
                let archive_kind = archive_trash_kind(archive);
                let kind = scheduled_both_kind(
                    search_kind,
                    archive_kind,
                    search.trashed > 0 || archive.trashed > 0,
                );
                let message = JobText::compose(
                    "Search: {}; Archive: {}",
                    [
                        search_trash_summary(search, false),
                        archive_trash_summary(archive, false),
                    ],
                );
                // Passes may intersect and an incomplete scan has no reliable denominator.
                cleanup_result(message, kind, JobOutcomeCounts::default())
            }
        }
    }

    pub(super) fn run_search_and_trash_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SearchAndTrash,
            "Searching Google Photos matches...",
        );
        let settings = self
            .config
            .load_runtime_settings(None, None, None, dry_run, true)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        let sum = search_and_trash_pass_with_progress(
            &settings,
            &self.db_path,
            None,
            dry_run,
            Some(&shutdown.stop_event),
            true,
            &mut self.search_progress(progress, JobPhase::SearchAndTrash),
        )?;
        Self::search_trash_job_result(&sum, dry_run)
    }

    pub(super) fn search_trash_job_result(
        sum: &SearchTrashSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        cleanup_result(
            search_trash_summary(sum, dry_run),
            search_trash_kind(sum),
            cleanup_counts(
                sum.status.can_apply(sum.completed_sources) && !dry_run,
                sum.trashed,
                sum.matched,
                sum.unique_skipped.or(Some(sum.skipped_excluded)),
                sum.failed,
                sum.not_completed,
            ),
        )
    }

    pub(super) fn run_search_and_archive_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SearchAndArchive,
            "Searching Google Photos matches to archive...",
        );
        let settings = self
            .config
            .load_runtime_settings(None, None, None, dry_run, true)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        let sum = search_and_archive_pass(
            &settings,
            &self.db_path,
            None,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Self::search_archive_job_result(&sum, dry_run)
    }

    pub(super) fn search_archive_job_result(
        sum: &SearchArchiveSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        cleanup_result(
            search_archive_summary(sum, dry_run),
            search_outcome_kind(
                sum.status,
                sum.sources_checked,
                sum.matched,
                sum.failed,
                sum.not_completed,
            ),
            cleanup_counts(
                sum.status.can_apply(sum.completed_sources) && !dry_run,
                sum.archived,
                sum.matched,
                sum.unique_skipped.or(Some(sum.skipped_excluded)),
                sum.failed,
                sum.not_completed,
            ),
        )
    }

    pub(super) fn run_archive_to_trash_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::ArchiveToTrash,
            "Listing Google Photos Archive items to trash...",
        );
        let gp_auth_data = self.load_gp_auth_data()?;
        let sum = archive_to_trash_pass(
            &gp_auth_data,
            &self.db_path,
            None,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Self::archive_trash_job_result(&sum, dry_run)
    }

    pub(super) fn archive_trash_job_result(
        sum: &ArchiveTrashSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        let counts = if sum.scan_stopped {
            JobOutcomeCounts::default()
        } else {
            cleanup_counts(
                !dry_run,
                sum.trashed,
                sum.matched_uploaded,
                NonZeroUsize::new(
                    sum.skipped_untracked + sum.skipped_not_uploaded + sum.skipped_local_trashed,
                )
                .map(NonZeroUsize::get),
                sum.failed,
                sum.not_completed,
            )
        };
        cleanup_result(
            archive_trash_summary(sum, dry_run),
            archive_trash_kind(sum),
            counts,
        )
    }

    pub(super) fn run_restore_trash_job(
        &self,
        keyword: &str,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(DesktopJobError::MissingArg(
                "Keyword is required for restore_trash",
            ));
        }
        self.set_job_progress(
            progress,
            JobPhase::RestoreTrash,
            JobText::new("Restoring items for '{}'...", [keyword.to_owned()]),
        );
        let gp_auth_data = self.load_gp_auth_if_live(dry_run)?;
        let report = restore_trash_report(
            &gp_auth_data,
            &self.db_path,
            None,
            keyword,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Ok(Self::restore_trash_job_result(report, keyword, dry_run))
    }

    pub(super) fn restore_trash_job_result(
        report: RestoreReport,
        keyword: &str,
        dry_run: bool,
    ) -> JobCompletion {
        let kind = if report.candidate_keys == 0 {
            JobOutcomeKind::NoMatches
        } else {
            JobOutcomeKind::Completed
        };
        // Preserve the legacy IPC counts, whose live unit is local rows.
        let counts = JobOutcomeCounts {
            processed: (!dry_run).then_some(report.updated_rows as u64),
            matched: dry_run.then_some(report.candidate_keys as u64),
            failed: Some(0),
            ..Default::default()
        };
        let legacy_count = report.legacy_count(dry_run);
        let summary = if dry_run {
            format!("[dry-run] Would restore {legacy_count} photo(s) for '{keyword}'")
        } else {
            format!("Restored {legacy_count} photo(s) for '{keyword}'")
        };
        let text = if let Some(not_listed) = report.not_listed_keys {
            if report.accepted_batches == 0 {
                JobText::new(
                    "Restore for '{}': none of {} unique candidates were listed in the completed Trash scan. No restore requests were sent; permanent deletion was not established.",
                    [keyword.to_owned(), report.candidate_keys.to_string()],
                )
            } else {
                JobText::new(
                    "Restore for '{}': {} unique candidates; {} not listed in the completed Trash scan (not proof of permanent deletion). Google Photos accepted {} batch(es) for {} unique keys; {} library records updated. Individual photos were not confirmed.",
                    [
                        keyword.to_owned(),
                        report.candidate_keys.to_string(),
                        not_listed.to_string(),
                        report.accepted_batches.to_string(),
                        report.accepted_keys.to_string(),
                        report.updated_rows.to_string(),
                    ],
                )
            }
        } else {
            JobText::new(
                "Restore candidates in the library database for '{}': {} unique keys. Google Photos Trash was not checked and no restore requests were sent.",
                [keyword.to_owned(), report.candidate_keys.to_string()],
            )
        };
        JobCompletion::with_local_text(summary, text, kind, counts)
    }
}
