//! Maintenance job lanes, resource locking, and execution handlers for [`JobRunner`].

use crate::jobs::{DesktopJobError, JobCompletion, JobRunner};
use crate::types::{
    ActionRespDto, BackendError, JobKind, JobProgressDto, JobStartReq, SyncStartReq,
};
use std::sync::{Arc, Mutex};
use w2g_core::shutdown::GracefulShutdown;
use w2g_sync::maint::set_covers::ExactCoverScope;

pub(super) enum CoverJobScope {
    Legacy(Option<String>),
    Exact(ExactCoverScope),
}

pub(super) enum MaintJobReq {
    SetCovers {
        scope: CoverJobScope,
        dry_run: bool,
        force: bool,
    },
    SetSortOrder {
        album: Option<String>,
        dry_run: bool,
    },
    SearchAndTrash {
        dry_run: bool,
    },
    SearchAndArchive {
        dry_run: bool,
    },
    ArchiveToTrash {
        dry_run: bool,
    },
    RestoreTrash {
        keyword: String,
        dry_run: bool,
    },
    CheckDb,
    Vacuum,
    ResetAccount {
        uid: String,
        wipe: bool,
        dry_run: bool,
    },
}

impl JobRunner {
    pub(crate) fn start_job(
        self: &Arc<Self>,
        req: JobStartReq,
    ) -> Result<ActionRespDto, BackendError> {
        let job_kind = req.kind();
        let dry_run = req.is_dry_run();
        let maint_req = match req {
            JobStartReq::Sync { album, dry_run } => {
                return self.start_sync(&SyncStartReq {
                    album,
                    uids: None,
                    wall_pages: None,
                    dry_run,
                });
            }
            JobStartReq::SetCovers {
                album,
                dry_run,
                force,
            } => MaintJobReq::SetCovers {
                scope: CoverJobScope::Legacy(album),
                dry_run,
                force,
            },
            JobStartReq::SetSortOrder { album, dry_run } => {
                MaintJobReq::SetSortOrder { album, dry_run }
            }
            JobStartReq::SearchAndTrash { dry_run } => MaintJobReq::SearchAndTrash { dry_run },
            JobStartReq::SearchAndArchive { dry_run } => MaintJobReq::SearchAndArchive { dry_run },
            JobStartReq::ArchiveToTrash { dry_run } => MaintJobReq::ArchiveToTrash { dry_run },
            JobStartReq::RestoreTrash { keyword, dry_run } => {
                MaintJobReq::RestoreTrash { keyword, dry_run }
            }
            JobStartReq::CheckDb => MaintJobReq::CheckDb,
            JobStartReq::Vacuum => MaintJobReq::Vacuum,
            JobStartReq::ResetAccount { uid, wipe, dry_run } => {
                MaintJobReq::ResetAccount { uid, wipe, dry_run }
            }
        };

        self.start_maintenance_job(maint_req, job_kind, dry_run)
    }

    pub(crate) fn start_exact_cover_job(
        self: &Arc<Self>,
        scope: ExactCoverScope,
        dry_run: bool,
        force: bool,
    ) -> Result<ActionRespDto, BackendError> {
        self.start_maintenance_job(
            MaintJobReq::SetCovers {
                scope: CoverJobScope::Exact(scope),
                dry_run,
                force,
            },
            JobKind::SetCovers,
            dry_run,
        )
    }

    fn start_maintenance_job(
        self: &Arc<Self>,
        maint_req: MaintJobReq,
        job_kind: JobKind,
        dry_run: bool,
    ) -> Result<ActionRespDto, BackendError> {
        // Keep Sync/Watch from changing tracked ownership between the scope check and the RPC.
        // Acquire the DB lock before the maintenance lock, as for scheduled cleanup.
        let db_run = matches!(
            maint_req,
            MaintJobReq::SearchAndTrash { dry_run: false }
                | MaintJobReq::SearchAndArchive { dry_run: false }
                | MaintJobReq::SetCovers {
                    scope: CoverJobScope::Exact(_),
                    dry_run: false,
                    ..
                }
        )
        .then(|| self.config.acquire_run_lock())
        .transpose()?;
        let (lane, maybe_lock) = self.classify_and_lock_maint_job(&maint_req, job_kind)?;
        let album = match &maint_req {
            MaintJobReq::SetCovers {
                scope: CoverJobScope::Exact(scope),
                ..
            } => Some(match scope {
                ExactCoverScope::LogicalAlbum { name, .. }
                | ExactCoverScope::Pinned { title: name, .. } => name.clone(),
                ExactCoverScope::Collection {
                    name, start_year, ..
                } => format!("{name} ({start_year})"),
            }),
            MaintJobReq::SetCovers {
                scope: CoverJobScope::Legacy(album),
                ..
            }
            | MaintJobReq::SetSortOrder { album, .. } => album.clone(),
            _ => None,
        };
        self.spawn_maint_lane_job(
            lane,
            job_kind,
            dry_run,
            maybe_lock,
            album,
            move |runner, shutdown, progress| {
                let _db_run = db_run;
                runner.execute_maintenance_job(&maint_req, shutdown, progress)
            },
        )
    }

    fn execute_maintenance_job(
        &self,
        req: &MaintJobReq,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        match req {
            MaintJobReq::SetCovers {
                scope,
                dry_run,
                force,
            } => self.run_set_covers_job(scope, *dry_run, *force, shutdown, progress),
            MaintJobReq::SetSortOrder { album, dry_run } => {
                self.run_set_sort_order_job(album.as_ref(), *dry_run, shutdown, progress)
            }
            MaintJobReq::SearchAndTrash { dry_run } => {
                self.run_search_and_trash_job(*dry_run, shutdown, progress)
            }
            MaintJobReq::SearchAndArchive { dry_run } => {
                self.run_search_and_archive_job(*dry_run, shutdown, progress)
            }
            MaintJobReq::ArchiveToTrash { dry_run } => {
                self.run_archive_to_trash_job(*dry_run, shutdown, progress)
            }
            MaintJobReq::RestoreTrash { keyword, dry_run } => {
                self.run_restore_trash_job(keyword, *dry_run, shutdown, progress)
            }
            MaintJobReq::CheckDb => self.run_check_db_job(progress).map(JobCompletion::from),
            MaintJobReq::Vacuum => self.run_vacuum_job(progress).map(JobCompletion::from),
            MaintJobReq::ResetAccount { uid, wipe, dry_run } => self
                .run_reset_account_job(uid, *wipe, *dry_run, progress)
                .map(JobCompletion::from),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DesktopJobError, JobRunner};
    use crate::jobs::maintenance_cleanup::{
        no_mutation_text, search_archive_summary, search_trash_summary,
    };
    use crate::types::JobOutcomeKind;
    use w2g_core::config_profiles::ScheduledCleanup;
    use w2g_sync::maint::album_split::AlbumRepairSummary;
    use w2g_sync::maint::search_trash::{
        ArchiveTrashSummary, AutoTrashSummary, SearchArchiveSummary, SearchScanStatus,
        SearchTrashSummary,
    };

    #[test]
    fn blocked_search_wire_summary_matches_the_cli_with_and_without_missing_collections() {
        for status in [
            SearchScanStatus::Stopped,
            SearchScanStatus::Stalled,
            SearchScanStatus::Deferred,
            SearchScanStatus::Partial,
            SearchScanStatus::Unavailable,
        ] {
            for missing in [
                Vec::new(),
                vec![
                    "name with {} and quotes".to_owned(),
                    "search was stopped".to_owned(),
                ],
            ] {
                assert_eq!(
                    no_mutation_text(status, 3, &missing).english(),
                    status.no_mutation_message(3, &missing)
                );
            }
        }
    }

    #[test]
    fn search_receipts_distinguish_completed_sources_from_checked_sources() {
        for (checked, status, suffix) in [
            (
                2,
                SearchScanStatus::Partial,
                "Sources completed: 1 of 2 checked · search quota interrupted the scan after some required pages",
            ),
            (
                1,
                SearchScanStatus::Complete,
                "Sources completed: 1 of 1 checked",
            ),
        ] {
            let trash = SearchTrashSummary {
                sources_checked: checked,
                completed_sources: 1,
                matched: 3,
                trashed: 3,
                status,
                ..Default::default()
            };
            let archive = SearchArchiveSummary {
                sources_checked: checked,
                completed_sources: 1,
                matched: 3,
                archived: 3,
                status,
                ..Default::default()
            };
            for (receipt, action) in [
                (search_trash_summary(&trash, true), "[dry-run] Matches: 3"),
                (
                    search_trash_summary(&trash, false),
                    "Trashed 3 of 3 matched item(s)",
                ),
                (
                    search_archive_summary(&archive, true),
                    "[dry-run] Unarchived matches: 3",
                ),
                (
                    search_archive_summary(&archive, false),
                    "Archived 3 of 3 matched item(s)",
                ),
            ] {
                assert_eq!(receipt.english(), format!("{action} · {suffix}"));
            }
        }
        for dry_run in [true, false] {
            for receipt in [
                search_trash_summary(&SearchTrashSummary::default(), dry_run),
                search_archive_summary(&SearchArchiveSummary::default(), dry_run),
            ] {
                assert_eq!(receipt.english(), "No eligible search source was checked.");
            }
        }
    }

    #[test]
    fn mixed_search_reports_completed_changes_and_collection_page_limits() {
        let sum = SearchTrashSummary {
            sources_checked: 2,
            completed_sources: 2,
            matched: 3,
            trashed: 3,
            status: SearchScanStatus::Partial,
            capped_collections: vec!["Fixture {}".to_owned()],
            ..Default::default()
        };
        let Err(DesktopJobError::Outcome {
            summary, details, ..
        }) = JobRunner::search_trash_job_result(&sum, false)
        else {
            panic!("the last collection ran out of quota");
        };
        assert_eq!(details.kind, JobOutcomeKind::RateLimited);
        assert_eq!(details.counts.processed, Some(3));
        assert!(summary.contains("Trashed 3 of 3"));
        assert!(summary.contains("Reached the page limit for Fixture {}"));
        assert!(!summary.contains("no search-driven changes"));
    }

    #[test]
    fn mixed_cleanup_translates_both_passes_without_translating_collection_names() {
        let sum = AutoTrashSummary {
            search: SearchTrashSummary {
                status: SearchScanStatus::Stopped,
                matched: 3,
                unavailable_collections: vec!["search was stopped".to_owned()],
                ..Default::default()
            },
            archive: ArchiveTrashSummary {
                archived_remote: 10,
                matched_uploaded: 2,
                trashed: 2,
                ..Default::default()
            },
        };
        let Err(DesktopJobError::Outcome {
            summary,
            local_summary,
            details,
        }) = JobRunner::auto_trash_job_result(&sum, ScheduledCleanup::Both)
        else {
            panic!("a mixed partial run must not be reported as a completed or safe-canceled job");
        };
        assert_eq!(details.kind, JobOutcomeKind::ApplyIncomplete);
        assert_eq!(
            summary,
            "Search: search was stopped; no search-driven changes were made. 3 matches observed in scanned sources. Unavailable: search was stopped.; Archive: Trashed 2 of 2 uploaded Archive item(s) (10 listed in Google Photos Archive)"
        );
        let display = local_summary.0.render(|key| match key {
            "Search: {}; Archive: {}" => "S: {}; A: {}",
            "search was stopped" => "STOP",
            "no search-driven changes were made. {} matches observed in scanned sources." => {
                "NO WRITES ({})."
            }
            "Unavailable: {}." => "MISSING: {}.",
            "Trashed {} of {} uploaded Archive item(s) ({} listed in Google Photos Archive)" => {
                "TRASH {}/{}/{}"
            }
            _ => key,
        });
        assert_eq!(
            display,
            "S: STOP; NO WRITES (3). MISSING: search was stopped.; A: TRASH 2/2/10"
        );
    }

    #[test]
    fn repair_stop_does_not_hide_a_persisted_failure() {
        let mut summary = AlbumRepairSummary {
            stopped: true,
            processed: 2,
            completed: 1,
            failed: vec![(
                "fixture album".to_owned(),
                "invalid destination binding".to_owned(),
            )],
            ..AlbumRepairSummary::default()
        };
        let Err(DesktopJobError::Outcome {
            summary: message,
            details,
            ..
        }) = JobRunner::repair_job_result(&summary)
        else {
            panic!("a failed repair must not be reported as completed");
        };
        assert_eq!(details.kind, JobOutcomeKind::ApplyIncomplete);
        assert_eq!(
            (details.counts.processed, details.counts.failed),
            (Some(2), Some(1))
        );
        assert!(message.contains("stopped with 1 failure(s)"));
        assert!(message.contains("invalid destination binding"));

        summary.failed.clear();
        summary.processed = 1;
        let Err(DesktopJobError::Outcome { details, .. }) = JobRunner::repair_job_result(&summary)
        else {
            panic!("a clean repair stop must not be reported as completed");
        };
        assert_eq!(details.kind, JobOutcomeKind::Interrupted);
        assert_eq!(
            (details.counts.processed, details.counts.failed),
            (Some(1), Some(0))
        );
    }
}
