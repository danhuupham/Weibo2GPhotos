use super::super::outcome::DesktopJobError;
use super::super::slots::{JobSlotTarget, MaintLane};
use super::*;
use crate::scheduler::CleanupScheduleSnapshot;

#[test]
fn scheduled_archive_keeps_its_kind_counts_and_localized_summary() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::GphotosSearch,
                kind: JobKind::SearchAndTrash,
            },
            false,
        )
        .unwrap();
    let release = start_held_fixture(
        &runner,
        slot,
        JobKind::SearchAndTrash,
        JobPhase::ArchiveToTrash,
        || {
            use w2g_sync::maint::search_trash::ArchiveTrashSummary;
            JobRunner::archive_trash_job_result(
                &ArchiveTrashSummary {
                    archived_remote: 5,
                    matched_uploaded: 2,
                    trashed: 2,
                    skipped_untracked: 1,
                    skipped_not_uploaded: 1,
                    skipped_local_trashed: 1,
                    explicitly_unarchived_rows: 2,
                    ..Default::default()
                },
                false,
            )
        },
    );
    release.send(()).unwrap();
    runner.drain_worker_blocking();
    let rows = db.job_runs.recent(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "archive_to_trash");
    assert_eq!(rows[0].processed, Some(2));
    assert_eq!(rows[0].skipped, Some(3));
    let text: JobText = serde_json::from_str(&rows[0].summary).unwrap();
    let english = text.english();
    assert!(
        english.contains(
            "Trashed 2 of 2 uploaded Archive item(s) (5 listed in Google Photos Archive)"
        )
    );
    assert!(english.contains("Archive skipped: 1 with no matching local key · 1 not uploaded · 1 already marked trashed locally"));
    assert!(english.contains("Archive listing returned 2 rows explicitly not archived; ignored."));
}

#[test]
fn search_and_trash_history_preserves_measured_scan_results_and_private_errors() {
    use w2g_gphotos::search::SearchSourceKind;
    use w2g_sync::maint::search_trash::{
        SearchScanStatus, SearchSourceStatus, SearchSourceSummary, SearchTrashSummary,
    };

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    SyncDatabase::open(&runner.db_path).unwrap().close();
    let kind = JobKind::SearchAndTrash;
    for private_error in [false, true] {
        let slot = runner
            .reserve_slot(
                JobSlotTarget::Maint {
                    lane: MaintLane::GphotosSearch,
                    kind,
                },
                false,
            )
            .unwrap();
        let release =
            start_held_fixture(&runner, slot, kind, JobPhase::SearchAndTrash, move || {
                if private_error {
                    return Err(DesktopJobError::Message("private provider detail".into()));
                }
                JobRunner::search_trash_job_result(
                    &SearchTrashSummary {
                        status: SearchScanStatus::Partial,
                        sources_checked: 2,
                        completed_sources: 1,
                        required_pages_read: 4,
                        matched: 3,
                        trashed: 3,
                        skipped_excluded: 2,
                        unique_skipped: Some(5),
                        source_results: vec![
                            SearchSourceSummary {
                                kind: SearchSourceKind::Keyword,
                                label: "Aster {Vale}".into(),
                                status: SearchSourceStatus::Planned,
                                found: 8,
                                uploaded: 5,
                                skipped_untracked: 1,
                                skipped_local_trashed: 2,
                                skipped_other_status: 0,
                                excluded: 2,
                                already_archived: 0,
                                eligible: 3,
                                applied: 3,
                                failed: 0,
                                not_completed: 0,
                            },
                            SearchSourceSummary {
                                kind: SearchSourceKind::Keyword,
                                label: "Bảo Lam".into(),
                                status: SearchSourceStatus::Incomplete,
                                found: 0,
                                uploaded: 0,
                                skipped_untracked: 0,
                                skipped_local_trashed: 0,
                                skipped_other_status: 0,
                                excluded: 0,
                                already_archived: 0,
                                eligible: 0,
                                applied: 0,
                                failed: 0,
                                not_completed: 0,
                            },
                        ],
                        ..Default::default()
                    },
                    false,
                )
            });
        release.send(()).unwrap();
        runner.drain_worker_blocking();
    }
    let path = runner.db_path.clone();
    drop(runner);
    let rows = w2g_db::ReadOnlyDb::open(&path)
        .unwrap()
        .get_recent_job_runs(2)
        .unwrap();
    assert_eq!(rows[0].error.as_deref(), Some("private provider detail"));
    assert!(rows[0].summary.is_empty());
    let partial = &rows[1];
    assert_eq!(partial.outcome, "rate_limited");
    assert_eq!((partial.processed, partial.skipped), (Some(3), Some(5)));
    let receipt: JobText = serde_json::from_str(&partial.summary)
        .expect("a partial search must still leave a localized receipt in History");
    assert!(receipt.english().contains("Trashed 3 of 3"));
    assert!(
        receipt
            .english()
            .contains("Sources completed: 1 of 2 checked")
    );
    let lines = receipt.english();
    assert!(!lines.contains("Required pages read"));
    assert!(lines.contains(r#"Keyword "Aster {Vale}": Found 8 · Matched uploads 5 · Eligible 3 · Skipped 5 (1 without a matching local key, 2 marked trashed locally, 0 with another local status, 2 album-filtered, 0 already archived) · Trashed 3 · Failed 0 · Not completed 0"#));
    assert!(lines.contains(r#"Keyword "Bảo Lam": Search source did not complete"#));
    assert!(lines.contains("Source counts may overlap"));
    assert!(lines.lines().count() >= 4);
    assert!(
        partial.error.is_none(),
        "a structured receipt is not a raw diagnostic"
    );
}

#[test]
fn partial_archive_cleanup_history_preserves_receipts_after_restart() {
    use std::num::NonZeroUsize;
    use w2g_gphotos::search::SearchSourceKind;
    use w2g_sync::maint::search_trash::{
        ArchiveTrashSummary, SearchArchiveSummary, SearchScanStatus, SearchSourceStatus,
        SearchSourceSummary,
    };

    const PROVIDER_ERROR: &str = "private provider detail";
    // Manual Search & Archive, manual Archive to Trash, and the scheduled
    // Archive-only pass (which occupies the Search & Trash worker slot).
    for (kind, phase, persisted_kind) in [
        (
            JobKind::SearchAndArchive,
            JobPhase::SearchAndArchive,
            JobKind::SearchAndArchive,
        ),
        (
            JobKind::ArchiveToTrash,
            JobPhase::ArchiveToTrash,
            JobKind::ArchiveToTrash,
        ),
        (
            JobKind::SearchAndTrash,
            JobPhase::ArchiveToTrash,
            JobKind::ArchiveToTrash,
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let runner = make_test_runner(dir.path());
        let path = runner.db_path.clone();
        SyncDatabase::open(&path).unwrap().close();
        let mut receipts = Vec::new();
        let cases: &[_] = if phase == JobPhase::SearchAndArchive {
            &[
                (Some(SearchScanStatus::Partial), JobOutcomeKind::RateLimited),
                (
                    Some(SearchScanStatus::Complete),
                    JobOutcomeKind::ApplyIncomplete,
                ),
                (None, JobOutcomeKind::Failed),
            ]
        } else {
            &[
                (
                    Some(SearchScanStatus::Complete),
                    JobOutcomeKind::ApplyIncomplete,
                ),
                (None, JobOutcomeKind::Failed),
            ]
        };
        for &(status, expected) in cases {
            let slot = runner
                .reserve_slot(
                    JobSlotTarget::Maint {
                        lane: MaintLane::GphotosSearch,
                        kind,
                    },
                    false,
                )
                .unwrap();
            let release = start_held_fixture(&runner, slot, kind, phase, move || {
                let Some(status) = status else {
                    return Err(DesktopJobError::Message(PROVIDER_ERROR.into()));
                };
                let remaining = status.is_complete().then_some(NonZeroUsize::MIN);
                match phase {
                    JobPhase::SearchAndArchive => JobRunner::search_archive_job_result(
                        &SearchArchiveSummary {
                            status,
                            sources_checked: if status.is_complete() { 1 } else { 2 },
                            completed_sources: 1,
                            matched: 4,
                            archived: 4 - usize::from(remaining.is_some()),
                            not_completed: remaining,
                            unique_skipped: Some(2),
                            source_results: vec![SearchSourceSummary {
                                kind: SearchSourceKind::Keyword,
                                label: "Bảo Lam".into(),
                                status: SearchSourceStatus::Planned,
                                found: 6,
                                uploaded: 4,
                                skipped_untracked: 0,
                                skipped_local_trashed: 0,
                                skipped_other_status: 2,
                                excluded: 0,
                                already_archived: 0,
                                eligible: 4,
                                applied: 4 - usize::from(remaining.is_some()),
                                failed: 0,
                                not_completed: usize::from(remaining.is_some()),
                            }],
                            ..Default::default()
                        },
                        false,
                    ),
                    JobPhase::ArchiveToTrash => JobRunner::archive_trash_job_result(
                        &ArchiveTrashSummary {
                            archived_remote: 6,
                            matched_uploaded: 4,
                            trashed: 3,
                            not_completed: Some(NonZeroUsize::MIN),
                            skipped_untracked: 1,
                            skipped_not_uploaded: 1,
                            ..Default::default()
                        },
                        false,
                    ),
                    _ => unreachable!(),
                }
            });
            release.send(()).unwrap();
            runner.drain_worker_blocking();
            let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
            assert_eq!(outcome.kind, persisted_kind);
            assert!(outcome.is_failure());
            assert_eq!(outcome.outcome_kind(), expected);
            receipts.push((
                outcome.outcome_kind(),
                outcome.local_summary,
                outcome.error,
                outcome.details.unwrap().counts,
            ));
        }
        // No in-memory outcome/runner or open writer is used for these reads.
        drop(runner);
        let rows = w2g_db::ReadOnlyDb::open(&path)
            .unwrap()
            .get_recent_job_runs(10)
            .unwrap();
        assert_eq!(rows.len(), receipts.len());
        for (row, (kind, receipt, error, counts)) in rows.iter().rev().zip(receipts) {
            assert_eq!(row.kind, persisted_kind.as_str());
            assert_eq!(row.outcome, kind.as_str());
            assert_eq!(row.phase.as_deref(), Some(phase.as_str()));
            assert_eq!(row.processed, counts.processed.map(|n| n as i64));
            assert_eq!(row.skipped, counts.skipped.map(|n| n as i64));
            assert_eq!(row.remaining, counts.remaining.map(|n| n as i64));
            if let Some(receipt) = receipt {
                let decoded: JobText = serde_json::from_str(&row.summary)
                    .expect("non-success cleanup receipt must remain typed");
                assert_eq!(decoded, *receipt);
                assert_eq!(Some(decoded.english()), error);
                assert!(row.error.is_none(), "summary must not be a raw diagnostic");
                if persisted_kind == JobKind::SearchAndArchive {
                    assert!(decoded.english().contains("Keyword \"Bảo Lam\""));
                    assert!(decoded.english().contains("2 with another local status"));
                } else {
                    assert!(decoded.english().contains("Archive skipped: 1 with no matching local key · 1 not uploaded · 0 already marked trashed locally"));
                }
                assert!(matches!(
                    kind,
                    JobOutcomeKind::RateLimited | JobOutcomeKind::ApplyIncomplete
                ));
            } else {
                assert_eq!(row.error.as_deref(), Some(PROVIDER_ERROR));
                assert!(row.summary.is_empty());
            }
        }
    }
}

#[test]
fn search_results_distinguish_stopped_scan_from_zero_matches_and_other_blockers() {
    use w2g_sync::maint::search_trash::{
        SearchArchiveSummary, SearchScanStatus, SearchTrashSummary,
    };

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    for (status, expected) in [
        (SearchScanStatus::Stopped, JobOutcomeKind::Cancelled),
        (SearchScanStatus::Unavailable, JobOutcomeKind::MissingSource),
        (SearchScanStatus::Deferred, JobOutcomeKind::RateLimited),
        (SearchScanStatus::Partial, JobOutcomeKind::RateLimited),
        (SearchScanStatus::Stalled, JobOutcomeKind::ScanIncomplete),
        (SearchScanStatus::Complete, JobOutcomeKind::NoMatches),
    ] {
        let trash = SearchTrashSummary {
            sources_checked: 1,
            status,
            ..Default::default()
        };
        let archive = SearchArchiveSummary {
            sources_checked: 1,
            status,
            ..Default::default()
        };
        for (kind, result) in [
            (
                JobKind::SearchAndTrash,
                JobRunner::search_trash_job_result(&trash, false),
            ),
            (
                JobKind::SearchAndArchive,
                JobRunner::search_archive_job_result(&archive, false),
            ),
        ] {
            runner.finish_job_slot(1, kind, "fixture".into(), result);
            let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
            let counts = outcome.details.unwrap().counts;
            assert_eq!(outcome.outcome_kind(), expected);
            assert_eq!(outcome.ok, status.is_complete());
            assert_eq!(outcome.interrupted, expected == JobOutcomeKind::Cancelled);
            assert_eq!(counts.processed, status.is_complete().then_some(0));
            assert_eq!(failures.try_recv().is_ok(), outcome.is_failure());
        }
    }
    let no_scope = JobRunner::search_trash_job_result(&SearchTrashSummary::default(), true);
    runner.finish_job_slot(2, JobKind::SearchAndTrash, "fixture".into(), no_scope);
    assert_eq!(
        runner
            .snapshot_for_app_state()
            .last_outcome
            .unwrap()
            .outcome_kind(),
        JobOutcomeKind::NoEligibleSource
    );
}

fn finish_restore_fixture(
    runner: &Arc<JobRunner>,
    report: w2g_sync::maint::search_trash::RestoreReport,
    keyword: &'static str,
    dry_run: bool,
) -> LastJobOutcomeDto {
    // Exercise the real accepted slot, worker completion, and History write.
    // Only the completed provider report is synthetic.
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::RestoreTrash,
                kind: JobKind::RestoreTrash,
            },
            dry_run,
        )
        .unwrap();
    let job_id = slot.id;
    let release = start_held_fixture(
        runner,
        slot,
        JobKind::RestoreTrash,
        JobPhase::RestoreTrash,
        move || {
            Ok(JobRunner::restore_trash_job_result(
                report, keyword, dry_run,
            ))
        },
    );
    release
        .send(())
        .expect("release the synthetic restore worker");
    runner.drain_worker_blocking();
    let last = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(last.id, job_id);
    last
}

#[test]
fn bulk_restore_receipt_distinguishes_remote_acceptance_local_rows_and_unlisted_keys() {
    use w2g_sync::maint::search_trash::RestoreReport;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    SyncDatabase::open(&runner.db_path)
        .expect("create the disposable history database")
        .close();
    let keyword = "fixture {}";
    for (id, report, dry_run, kind, wire, english) in [
        (
            1,
            RestoreReport {
                candidate_keys: 2,
                not_listed_keys: Some(1),
                accepted_batches: 1,
                accepted_keys: 1,
                updated_rows: 2,
            },
            false,
            JobOutcomeKind::Completed,
            "Restored 2 photo(s) for 'fixture {}'",
            "Restore for 'fixture {}': 2 unique candidates; 1 not listed in the completed Trash scan (not proof of permanent deletion). Google Photos accepted 1 batch(es) for 1 unique keys; 2 library records updated. Individual photos were not confirmed.",
        ),
        (
            2,
            RestoreReport {
                candidate_keys: 1,
                not_listed_keys: Some(1),
                ..RestoreReport::default()
            },
            false,
            JobOutcomeKind::Completed,
            "Restored 0 photo(s) for 'fixture {}'",
            "Restore for 'fixture {}': none of 1 unique candidates were listed in the completed Trash scan. No restore requests were sent; permanent deletion was not established.",
        ),
        (
            3,
            RestoreReport {
                candidate_keys: 2,
                ..RestoreReport::default()
            },
            true,
            JobOutcomeKind::Completed,
            "[dry-run] Would restore 2 photo(s) for 'fixture {}'",
            "Restore candidates in the library database for 'fixture {}': 2 unique keys. Google Photos Trash was not checked and no restore requests were sent.",
        ),
        (
            4,
            RestoreReport::default(),
            false,
            JobOutcomeKind::NoMatches,
            "Restored 0 photo(s) for 'fixture {}'",
            "Restore candidates in the library database for 'fixture {}': 0 unique keys. Google Photos Trash was not checked and no restore requests were sent.",
        ),
    ] {
        let last = finish_restore_fixture(&runner, report, keyword, dry_run);
        assert_eq!(last.outcome_kind(), kind);
        assert_eq!(last.summary, wire);
        assert!(last.ok && !last.is_failure());
        let counts = last.details.unwrap().counts;
        assert_eq!(
            counts.processed,
            (!dry_run).then_some(report.updated_rows as u64)
        );
        assert_eq!(
            counts.matched,
            dry_run.then_some(report.candidate_keys as u64)
        );
        let text = last.local_summary.as_deref().unwrap();
        assert_eq!(text.english(), english);
        // Activity uses the local producer copy. History must persist
        // that actual tagged message rather than the legacy IPC English.
        let db = w2g_db::ReadOnlyDb::open(&runner.db_path).unwrap();
        let rows = db.get_recent_job_runs(10).unwrap();
        assert_eq!(rows.len(), id);
        let stored = &rows[0];
        assert_eq!(stored.kind, JobKind::RestoreTrash.as_str());
        assert_eq!(stored.outcome, kind.as_str());
        assert_eq!(stored.dry_run, dry_run);
        assert_eq!(
            stored.phase.as_deref(),
            Some(JobPhase::RestoreTrash.as_str())
        );
        assert_eq!(stored.processed, counts.processed.map(|n| n as i64));
        assert_eq!(stored.matched, counts.matched.map(|n| n as i64));
        let decoded: JobText = serde_json::from_str(&stored.summary).unwrap();
        assert_eq!(&decoded, text);
        assert_eq!(decoded.english(), english);
        let json = serde_json::to_value(&last).unwrap();
        assert_eq!(json["summary"], wire);
        assert!(json.get("local_summary").is_none());
    }
}

#[test]
fn scheduled_cleanup_pre_scan_stop_is_not_a_failure_but_partial_restore_is() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    let kind = JobKind::SearchAndTrash;
    let result = Err(MaintError::ScheduledCleanupStoppedBeforeScan.into());
    runner.finish_job_slot(1, kind, "fixture".into(), result);
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert!(!outcome.ok && outcome.interrupted && !outcome.is_failure());
    assert_eq!(
        outcome.summary,
        MaintError::ScheduledCleanupStoppedBeforeScan.to_string()
    );
    assert!(outcome.error.is_none());
    assert!(matches!(
        failures.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    let watch = LiveWatchStatusDto::default();
    assert_eq!(runner.tray_snapshot(&watch).visual, TrayVisualState::Idle);

    // A partial restore still needs attention: preserve its failure alert and progress detail.
    runner.finish_job_slot(
        2,
        JobKind::RestoreTrash,
        "fixture".into(),
        Err(MaintError::RestoreApplyInterrupted { persisted: 2 }.into()),
    );
    assert_eq!(failures.try_recv().unwrap().id, 2);
    let partial = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert!(partial.is_failure() && !partial.interrupted);
    assert_eq!(partial.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
    assert_eq!(partial.details.unwrap().counts.processed, Some(2));
    assert!(
        partial
            .error
            .as_deref()
            .unwrap()
            .contains("2 database row(s) already restored")
    );
    assert_eq!(runner.tray_snapshot(&watch).visual, TrayVisualState::Error);
}

#[test]
fn archive_scan_cancel_and_partial_apply_have_distinct_activity_outcomes() {
    use std::num::NonZeroUsize;
    use w2g_core::config_profiles::ScheduledCleanup;
    use w2g_sync::maint::search_trash::{
        ArchiveTrashSummary, AutoTrashSummary, SearchScanStatus, SearchTrashSummary,
    };

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    let mut summary = AutoTrashSummary::default();
    let manual = |sum: &AutoTrashSummary| JobRunner::archive_trash_job_result(&sum.archive, false);
    let scheduled = |sum: &AutoTrashSummary| {
        JobRunner::auto_trash_job_result(sum, ScheduledCleanup::ArchiveToTrash)
    };
    let snapshot = |result| {
        runner.finish_job_slot(1, JobKind::ArchiveToTrash, "fixture".into(), result);
        runner.snapshot_for_app_state().last_outcome.unwrap()
    };

    for result in [manual(&summary), scheduled(&summary)] {
        let completed = snapshot(result);
        assert!(completed.ok && !completed.interrupted && completed.error.is_none());
    }
    summary.archive.scan_stopped = true;
    for result in [manual(&summary), scheduled(&summary)] {
        let stopped = snapshot(result);
        assert!(!stopped.ok && stopped.interrupted && !stopped.is_failure());
        assert!(stopped.error.is_none());
        assert_eq!(stopped.summary, ArchiveTrashSummary::SCAN_STOPPED_MESSAGE);
    }
    assert!(matches!(
        failures.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));

    summary.search.status = SearchScanStatus::Stopped;
    let cancelled = snapshot(JobRunner::auto_trash_job_result(
        &summary,
        ScheduledCleanup::Both,
    ));
    assert_eq!(cancelled.outcome_kind(), JobOutcomeKind::Cancelled);
    assert!(cancelled.error.is_none() && failures.try_recv().is_err());

    summary.search = SearchTrashSummary {
        matched: 2,
        trashed: 2,
        ..SearchTrashSummary::default()
    };
    let both = snapshot(JobRunner::auto_trash_job_result(
        &summary,
        ScheduledCleanup::Both,
    ));
    assert!(both.is_failure() && !both.interrupted);
    assert_eq!(both.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
    assert!(
        both.summary
            .contains("Search: Trashed 2 of 2 matched item(s)")
    );
    assert!(
        both.summary
            .contains(ArchiveTrashSummary::SCAN_STOPPED_MESSAGE)
    );

    summary.archive = ArchiveTrashSummary {
        matched_uploaded: 51,
        trashed: 50,
        not_completed: Some(NonZeroUsize::MIN),
        ..ArchiveTrashSummary::default()
    };
    for result in [manual(&summary), scheduled(&summary)] {
        let partial = snapshot(result);
        assert!(partial.is_failure() && !partial.interrupted);
        assert!(
            partial
                .summary
                .contains("50 of 51 trashed, 0 failed, 1 not completed")
        );
        assert!(
            !partial
                .summary
                .contains(ArchiveTrashSummary::SCAN_STOPPED_MESSAGE)
        );
    }
}

#[test]
fn interrupted_search_apply_is_not_a_successful_studio_job() {
    use std::num::NonZeroUsize;
    use w2g_sync::maint::search_trash::{SearchArchiveSummary, SearchTrashSummary};

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    for remaining in [Some(NonZeroUsize::MIN), None] {
        let applied = 51 - remaining.map_or(0, NonZeroUsize::get);
        let trash = SearchTrashSummary {
            matched: 51,
            trashed: applied,
            not_completed: remaining,
            ..Default::default()
        };
        let archive = SearchArchiveSummary {
            matched: 51,
            archived: applied,
            not_completed: remaining,
            ..Default::default()
        };
        for (kind, action, result) in [
            (
                JobKind::SearchAndTrash,
                "trashed",
                JobRunner::search_trash_job_result(&trash, false),
            ),
            (
                JobKind::SearchAndArchive,
                "archived",
                JobRunner::search_archive_job_result(&archive, false),
            ),
        ] {
            runner.finish_job_slot(1, kind, "fixture".into(), result);
            let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
            assert_eq!(outcome.kind, kind);
            assert_eq!(outcome.ok, remaining.is_none());
            let counts = outcome.details.unwrap().counts;
            assert_eq!(counts.matched, Some(51));
            assert_eq!(counts.processed, Some(applied as u64));
            assert_eq!(counts.remaining, remaining.map(|count| count.get() as u64));
            if remaining.is_some() {
                assert_eq!(outcome.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
                let message =
                    format!("Search apply stopped: 50 {action}, 0 failed, 1 not completed.");
                assert_eq!(outcome.summary, message);
                assert_eq!(outcome.error.as_deref(), Some(message.as_str()));
            } else {
                assert!(outcome.error.is_none());
            }
        }
    }
}

#[test]
fn cover_apply_requires_both_locks_in_every_scope() {
    use super::super::maintenance::CoverJobScope;
    use crate::types::JobStartReq;
    use w2g_core::models::PhotoStatus;
    use w2g_db::{PhotoRecord, PostRecord};
    use w2g_sync::maint::set_covers::ExactCoverScope;

    let dir = TempDir::new().unwrap();
    let gate = Arc::new(Mutex::new(None));
    let worker_gate = Arc::clone(&gate);
    // The real worker notifies before it begins its work. Stop there to observe
    // the locks while the job owns them, without any provider credentials.
    let runner = make_test_runner_with_notify(
        dir.path(),
        Arc::new(move || {
            if thread::current().name() == Some("w2g-desktop-job") {
                let pause: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)> =
                    w2g_core::lock_mutex(&worker_gate).take();
                if let Some((entered, resume)) = pause {
                    entered.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(10)).unwrap();
                }
            }
        }),
    );
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    let name = "Fixture";
    let destination = "synthetic-destination";
    db.albums
        .create_album_entry(&AlbumEntry::new(name, vec!["100".to_owned()]))
        .unwrap();
    db.albums.set_album_id(name, destination).unwrap();
    let mut photo = PhotoRecord::new("cover", "post", PhotoStatus::Uploaded);
    photo.media_key = Some("synthetic-media-key".into());
    photo.dedup_key = Some("synthetic-dedup-key".into());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post"],
            &[photo],
            Some(name),
            &[PostRecord::new("post")],
        )
        .unwrap();
    let pick = db.albums.set_cover_pick("100", "cover").unwrap().unwrap();
    let scope = ExactCoverScope::LogicalAlbum {
        name: name.into(),
        album_num: pick.album_num,
    };
    let mut run_lock = ProcessLock::new(runner.config.lock_path_default());
    let mut maint_lock = ProcessLock::for_resource(
        resolve_gphotos_maint_lock_path(dir.path()),
        GPHOTOS_MAINT_RESOURCE,
    );

    for scope in [
        CoverJobScope::Legacy(None),
        CoverJobScope::Legacy(Some(name.into())),
        CoverJobScope::Exact(scope),
        CoverJobScope::Exact(ExactCoverScope::Collection {
            name: name.into(),
            album_num: pick.album_num,
            start_year: pick.start_year,
        }),
        CoverJobScope::Exact(ExactCoverScope::Pinned {
            name: name.into(),
            title: name.into(),
            album_id: destination.into(),
            pick: Box::new(pick.clone()),
        }),
    ] {
        let start = |dry_run, force| match &scope {
            CoverJobScope::Legacy(album) => runner.start_job(JobStartReq::SetCovers {
                album: album.clone(),
                dry_run,
                force,
            }),
            CoverJobScope::Exact(scope) => {
                runner.start_exact_cover_job(scope.clone(), dry_run, force)
            }
        };
        let before = db.job_runs.recent(10).unwrap();
        for force in [false, true] {
            run_lock.acquire().unwrap();
            let rejected = start(false, force);
            // Drain even on the pre-fix code; the in-memory credential store is
            // empty and the worker therefore cannot make a remote request.
            runner.drain_worker_blocking();
            let error = rejected.unwrap_err();
            assert_eq!(error.kind, BackendErrorKind::Conflict);
            assert!(error.message.contains(".weibo2gphotos.lock"), "{error}");
            assert!(!maint_lock.probe());
            run_lock.release();

            maint_lock.acquire().unwrap();
            let error = start(false, force).unwrap_err();
            assert_eq!(error.kind, BackendErrorKind::Conflict);
            assert!(error.message.contains(".gphotos_maint.lock"), "{error}");
            assert!(
                !run_lock.probe(),
                "failed second acquire must release the first"
            );
            maint_lock.release();
        }
        assert!(runner.snapshot_for_app_state().active_jobs.is_empty());
        assert_eq!(db.job_runs.recent(10).unwrap().len(), before.len());
        assert_eq!(
            db.albums.list_covers(None).unwrap(),
            std::slice::from_ref(&pick)
        );

        // Neither lock belongs to a read-only cover preview.
        run_lock.acquire().unwrap();
        maint_lock.acquire().unwrap();
        assert!(start(true, true).unwrap().ok);
        runner.drain_worker_blocking();
        assert!(runner.snapshot_for_app_state().last_outcome.unwrap().ok);
        assert!(run_lock.probe() && maint_lock.probe());
        maint_lock.release();
        run_lock.release();

        let (entered, waiting) = mpsc::channel();
        let (resume, released) = mpsc::channel();
        *w2g_core::lock_mutex(&gate) = Some((entered, released));
        assert!(start(false, true).unwrap().ok);
        waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        let held = run_lock.probe() && maint_lock.probe();
        let snapshot = runner.snapshot_for_app_state();
        let own_lock = snapshot.holds_process_lock
            && snapshot.sync_start_blocked
            && runner
                .tray_snapshot(&LiveWatchStatusDto::default())
                .sync_start_blocked;
        resume.send(()).unwrap();
        runner.drain_worker_blocking();
        assert!(held, "both locks must reach the real worker");
        assert!(own_lock, "live Apply Covers owns the DB run lock");
        let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
        assert_eq!(outcome.kind, JobKind::SetCovers);
        assert!(!outcome.ok);
        assert!(outcome.error.unwrap().contains("GP_AUTH_DATA"));
        assert!(!run_lock.probe() && !maint_lock.probe());
        assert_eq!(
            db.albums.list_covers(None).unwrap(),
            std::slice::from_ref(&pick)
        );
        assert_eq!(
            db.albums.get_album_id(name).unwrap().as_deref(),
            Some(destination)
        );
    }
}

#[test]
fn live_restore_trash_serializes_with_sync_but_preview_is_lock_free() {
    use crate::types::JobStartReq;
    use w2g_core::models::PhotoStatus;
    use w2g_db::{PhotoRecord, PostRecord};

    let dir = TempDir::new().unwrap();
    let gate = Arc::new(Mutex::new(None));
    let worker_gate = Arc::clone(&gate);
    let runner = make_test_runner_with_notify(
        dir.path(),
        Arc::new(move || {
            if thread::current().name() == Some("w2g-desktop-job") {
                let pause: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)> =
                    w2g_core::lock_mutex(&worker_gate).take();
                if let Some((entered, resume)) = pause {
                    entered.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(10)).unwrap();
                }
            }
        }),
    );
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    let mut photo = PhotoRecord::new("restorable", "post", PhotoStatus::Trashed);
    photo.media_key = Some("fixture-media".to_owned());
    photo.dedup_key = Some("fixture-dedup".to_owned());
    photo.last_error = Some("search:fixture".to_owned());
    db.photos
        .record_batch_sync(
            "101",
            1,
            &["post"],
            &[photo],
            Some("Fixture"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    let before = db.job_runs.recent(10).unwrap();
    let start = |dry_run| {
        runner.start_job(JobStartReq::RestoreTrash {
            keyword: "fixture".to_owned(),
            dry_run,
        })
    };
    let mut run_lock = ProcessLock::new(runner.config.lock_path_default());
    let mut maint_lock = ProcessLock::for_resource(
        resolve_gphotos_maint_lock_path(dir.path()),
        GPHOTOS_MAINT_RESOURCE,
    );

    run_lock.acquire().unwrap();
    let rejected = start(false);
    // Also safe on a regression: the fixture's credential store is empty.
    runner.drain_worker_blocking();
    let error = rejected.unwrap_err();
    assert_eq!(error.kind, BackendErrorKind::Conflict);
    assert!(error.message.contains(".weibo2gphotos.lock"), "{error}");
    assert!(!maint_lock.probe());
    run_lock.release();

    maint_lock.acquire().unwrap();
    let error = start(false).unwrap_err();
    assert_eq!(error.kind, BackendErrorKind::Conflict);
    assert!(error.message.contains(".gphotos_maint.lock"), "{error}");
    assert!(
        !run_lock.probe(),
        "failure taking the second lock releases the first"
    );
    maint_lock.release();
    assert!(runner.snapshot_for_app_state().active_jobs.is_empty());
    assert_eq!(db.job_runs.recent(10).unwrap().len(), before.len());

    // A local preview may read while both live mutation locks are held.
    run_lock.acquire().unwrap();
    maint_lock.acquire().unwrap();
    assert!(start(true).unwrap().ok);
    runner.drain_worker_blocking();
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(outcome.kind, JobKind::RestoreTrash);
    assert!(outcome.ok);
    assert!(run_lock.probe() && maint_lock.probe());
    maint_lock.release();
    run_lock.release();

    // Observe the actual admitted job before any credential load or RPC.
    let (entered, waiting) = mpsc::channel();
    let (resume, released) = mpsc::channel();
    *w2g_core::lock_mutex(&gate) = Some((entered, released));
    assert!(start(false).unwrap().ok);
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    let held = run_lock.probe() && maint_lock.probe();
    let sync_rejected = runner.config.acquire_run_lock().is_err();
    let snapshot = runner.snapshot_for_app_state();
    let own_lock = snapshot.holds_process_lock
        && snapshot.sync_start_blocked
        && runner
            .tray_snapshot(&LiveWatchStatusDto::default())
            .sync_start_blocked;
    resume.send(()).unwrap();
    runner.drain_worker_blocking();
    assert!(held && sync_rejected);
    assert!(own_lock, "live Restore owns the DB run lock");
    assert!(!runner.snapshot_for_app_state().holds_process_lock);
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(outcome.kind, JobKind::RestoreTrash);
    assert!(!outcome.ok);
    assert!(outcome.error.unwrap().contains("GP_AUTH_DATA"));
    assert!(!run_lock.probe() && !maint_lock.probe());
    let saved = db.query_photo_detail("101", "restorable").unwrap().unwrap();
    assert_eq!(saved.item.status, "trashed");
    assert_eq!(saved.item.last_error.as_deref(), Some("search:fixture"));
}

#[test]
fn scheduled_gphotos_mutations_hold_both_locks_until_worker_exits() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut maint = ProcessLock::for_resource(
        resolve_gphotos_maint_lock_path(dir.path()),
        GPHOTOS_MAINT_RESOURCE,
    );
    let db = ProcessLock::new(runner.config.lock_path_default());
    let config = dir.path().join("config.toml");
    std::fs::write(&config, SCHEDULED_CLEANUP_FIXTURE).unwrap();
    let expected =
        CleanupScheduleSnapshot::from_doc(&w2g_core::config::load_config_doc(&config).unwrap())
            .unwrap();
    let sync = runner.config.acquire_run_lock().unwrap();
    for error in [
        runner.start_auto_trash(expected.clone()).unwrap_err(),
        runner.start_repair_job().unwrap_err(),
    ] {
        assert_eq!(error.kind, BackendErrorKind::Conflict);
    }
    assert!(!maint.probe());
    drop(sync);

    maint.acquire().unwrap();
    for error in [
        runner.start_auto_trash(expected.clone()).unwrap_err(),
        runner.start_repair_job().unwrap_err(),
    ] {
        assert_eq!(error.kind, BackendErrorKind::Conflict);
    }
    assert!(!db.probe());
    let maint_path = resolve_gphotos_maint_lock_path(dir.path());
    drop(maint);
    let maint = ProcessLock::for_resource(maint_path, GPHOTOS_MAINT_RESOURCE);

    for kind in [JobKind::SearchAndTrash, JobKind::AlbumRepair] {
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        runner
            .start_guarded_gphotos_job(kind, move |_, _, _| {
                started_tx
                    .send(())
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                finish_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                Ok("offline guarded job finished".to_owned().into())
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(db.probe());
        assert!(maint.probe());
        assert!(runner.config.acquire_run_lock().is_err());
        let snapshot = runner.snapshot_for_app_state();
        let own_lock = snapshot.holds_process_lock
            && snapshot.sync_start_blocked
            && runner
                .tray_snapshot(&LiveWatchStatusDto::default())
                .sync_start_blocked;
        finish_tx.send(()).unwrap();
        let workers = std::mem::take(&mut *w2g_core::lock_mutex(&runner.maint_workers));
        for worker in workers {
            worker.join().unwrap();
        }
        assert!(!db.probe());
        assert!(!maint.probe());
        assert!(own_lock, "{kind:?} owns the DB run lock");
        assert!(!runner.snapshot_for_app_state().holds_process_lock);
    }
}

#[test]
fn confirmed_cleanup_rejects_changed_scope_before_worker_remote_operations() {
    use w2g_core::config_profiles::{ScheduledCleanup, SearchTrashConfig};
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let _db = SyncDatabase::open(&runner.db_path).unwrap();
    // This is a valid but different authorized scope. If the worker forgot the
    // confirmation, it would proceed into the provider path rather than reject it.
    std::fs::write(
        dir.path().join("config.toml"),
        "[search_trash]\nscheduled_cleanup = \"search_and_trash\"\ncollections = [\"Receipts\"]\n",
    )
    .unwrap();
    let confirmed = SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::Both,
        ..Default::default()
    };
    runner.start_confirmed_cleanup(confirmed).unwrap();
    runner.drain_worker_blocking();
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert!(!outcome.ok);
    assert!(
        outcome
            .error
            .unwrap()
            .contains("Saved cleanup scope changed")
    );
}

#[test]
fn confirmed_cleanup_compares_keyword_priority_order() {
    use w2g_core::config_profiles::{KeywordScope, SearchTrashConfig};
    let mut expected = SearchTrashConfig::default();
    expected.keywords.insert("poster".into(), KeywordScope::All);
    expected.keywords.insert("gala".into(), KeywordScope::All);
    let mut reordered = expected.clone();
    reordered.keywords.swap_indices(0, 1);
    assert_eq!(expected, reordered);
    assert!(!JobRunner::same_cleanup_scope(&expected, &reordered));
    assert!(JobRunner::same_cleanup_scope(&expected, &expected));
}

const SCHEDULED_CLEANUP_FIXTURE: &str = r#"[desktop]
cleanup_enabled = true
auto_trash_times = ["16:35"]
[search_trash.keywords]
poster = "all"
gala = "all"
"#;

#[derive(Debug, Default)]
struct RefuseCleanupCredentials(std::sync::atomic::AtomicUsize);

impl w2g_core::credentials::CredentialStore for RefuseCleanupCredentials {
    fn get(
        &self,
        _: w2g_core::credentials::CredentialKey,
    ) -> Result<Option<String>, w2g_core::credentials::CredentialError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(w2g_core::credentials::CredentialError::StoreUnavailable(
            "fixture credential access refused".into(),
        ))
    }

    fn set(
        &self,
        _: w2g_core::credentials::CredentialKey,
        _: &str,
    ) -> Result<(), w2g_core::credentials::CredentialError> {
        panic!("unexpected credential mutation");
    }

    fn delete(
        &self,
        _: w2g_core::credentials::CredentialKey,
    ) -> Result<(), w2g_core::credentials::CredentialError> {
        panic!("unexpected credential mutation");
    }

    fn backend_label(&self) -> &'static str {
        "Refuse fixture credentials"
    }
}

#[test]
fn scheduled_cleanup_refuses_changed_due_snapshot_before_dispatch_and_worker_credentials() {
    use std::sync::atomic::Ordering;
    use w2g_core::config::load_config_doc;
    for edited in [
        SCHEDULED_CLEANUP_FIXTURE.replace("cleanup_enabled = true", "cleanup_enabled = false"),
        SCHEDULED_CLEANUP_FIXTURE.replace("16:35", "16:36"),
        SCHEDULED_CLEANUP_FIXTURE.replace("poster = ", "different = "),
        SCHEDULED_CLEANUP_FIXTURE.replace(
            "poster = \"all\"\ngala = \"all\"",
            "gala = \"all\"\nposter = \"all\"",
        ),
    ] {
        for edit_during_dispatch in [false, true] {
            let dir = TempDir::new().unwrap();
            let cfg_path = dir.path().join("config.toml");
            let db_path = dir.path().join("state.sqlite3");
            std::fs::write(&cfg_path, SCHEDULED_CLEANUP_FIXTURE).unwrap();
            let expected =
                CleanupScheduleSnapshot::from_doc(&load_config_doc(&cfg_path).unwrap()).unwrap();

            let mut photo = w2g_db::PhotoRecord::new(
                "picture",
                "post",
                w2g_core::models::PhotoStatus::Uploaded,
            );
            photo.dedup_key = Some("fixture-key".into());
            let db = SyncDatabase::open(&db_path).unwrap();
            db.photos
                .record_batch_sync(
                    "101",
                    1,
                    &["post"],
                    &[photo],
                    Some("Fixture"),
                    &[w2g_db::PostRecord::new("post")],
                )
                .unwrap();

            let credentials = Arc::new(RefuseCleanupCredentials::default());
            let config = Arc::new(ConfigService::with_credential_store(
                dir.path().to_path_buf(),
                cfg_path.clone(),
                db_path.clone(),
                credentials.clone(),
            ));
            // The first UI notification occurs synchronously after reserving the guarded
            // job and before spawning its worker; editing here needs no sleeps/hooks.
            let pending_edit = Mutex::new(edit_during_dispatch.then(|| edited.clone()));
            let notify_path = cfg_path.clone();
            let runner = JobRunner::new(
                dir.path().to_path_buf(),
                db_path.clone(),
                config,
                Arc::new(AuthProbe::new(dir.path().to_path_buf())),
                Arc::new(move || {
                    if let Some(next) = pending_edit.lock().unwrap().take() {
                        std::fs::write(&notify_path, next).unwrap();
                    }
                }),
                Arc::new(|| {}),
            );
            if edit_during_dispatch {
                runner.start_auto_trash(expected).unwrap();
                runner.drain_worker_blocking();
                let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
                assert!(!outcome.ok);
                assert!(outcome.error.unwrap().contains("Skipped this occurrence"));
            } else {
                std::fs::write(&cfg_path, &edited).unwrap();
                let error = runner.start_auto_trash(expected).unwrap_err();
                assert_ne!(
                    error.kind,
                    BackendErrorKind::Conflict,
                    "stale occurrence must not be requeued"
                );
                assert!(error.message.contains("Skipped this occurrence"));
                assert!(runner.snapshot_for_app_state().last_outcome.is_none());
            }
            assert_eq!(credentials.0.load(Ordering::SeqCst), 0);
            assert!(runner.config.acquire_run_lock().is_ok());
            assert!(
                !ProcessLock::for_resource(
                    resolve_gphotos_maint_lock_path(dir.path()),
                    GPHOTOS_MAINT_RESOURCE
                )
                .probe()
            );
            assert!(
                db.read_view()
                    .has_uploaded_dedup_key("fixture-key")
                    .unwrap()
            );
        }
    }
}

#[test]
fn manual_confirmed_cleanup_allows_disabled_clock_and_still_uses_confirmed_scope() {
    use std::sync::atomic::Ordering;
    use w2g_core::config::load_config_doc;
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(
        &config_path,
        SCHEDULED_CLEANUP_FIXTURE.replace("cleanup_enabled = true", "cleanup_enabled = false"),
    )
    .unwrap();
    let db = SyncDatabase::open(&db_path).unwrap();
    let expected = load_config_doc(&config_path).unwrap().search_trash;
    let credentials = Arc::new(RefuseCleanupCredentials::default());
    let config = Arc::new(ConfigService::with_credential_store(
        dir.path().to_path_buf(),
        config_path,
        db_path.clone(),
        credentials.clone(),
    ));
    let runner = JobRunner::new(
        dir.path().to_path_buf(),
        db_path,
        config,
        Arc::new(AuthProbe::new(dir.path().to_path_buf())),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    runner.start_confirmed_cleanup(expected).unwrap();
    runner.drain_worker_blocking();
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert!(!outcome.ok);
    assert!(
        outcome
            .error
            .unwrap()
            .contains("fixture credential access refused")
    );
    assert_eq!(credentials.0.load(Ordering::SeqCst), 1);
    drop(db);
}

#[test]
fn cleanup_settings_are_built_from_the_checked_document_not_reopened_on_disk() {
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&config_path, SCHEDULED_CLEANUP_FIXTURE).unwrap();
    let config = ConfigService::new(dir.path().to_path_buf(), config_path.clone(), db_path);
    let doc = config.load_fresh_config().unwrap();
    let expected = CleanupScheduleSnapshot::from_doc(&doc).unwrap();
    expected.verify(&doc).unwrap();

    // An edit after the guarded worker's final read cannot substitute other search
    // rules during credential resolution or Settings construction.
    std::fs::write(
        &config_path,
        SCHEDULED_CLEANUP_FIXTURE.replace("poster =", "different ="),
    )
    .unwrap();
    let settings = config.load_cleanup_settings(doc).unwrap();
    assert!(settings.search_trash.keywords.contains_key("poster"));
    assert!(!settings.search_trash.keywords.contains_key("different"));
}
