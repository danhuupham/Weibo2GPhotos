#[test]
fn stopped_repair_drain_does_not_claim_queued_work() {
    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(dir.path(), vec![]);
    db.albums
        .upsert_album_preserving_metadata(None, "fixture album", None, vec!["1001".to_owned()])
        .unwrap();
    let job = db.repair_jobs.enqueue("fixture album", "fixture").unwrap();
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let gp = mock_gp_client(&backend);
    let stop = StopEvent::new();
    stop.set();
    let summary = run_pending_repairs(&gp, &db, "fixture", Some(&stop), 8, 100).unwrap();
    assert!(summary.stopped);
    assert_eq!((summary.processed, summary.completed), (0, 0));
    assert_eq!(db.repair_jobs.list_due(1).unwrap()[0].job_id, job.job_id);
    assert!(backend.reordered.lock().unwrap().is_empty());
}

#[test]
fn stopped_manual_search_never_uses_an_incomplete_plan() {
    use w2g_sync::maint::search_trash::SearchScanStatus;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    record_budget_fixture(&db, "tracked", "dk1");
    let (backend, client) = budget_fixture_backend();
    let stop = StopEvent::new();
    stop.set();
    let trash = search_and_trash_pass_with_sleep(
        &settings,
        &db.db_path,
        Some(&client),
        false,
        Some(&stop),
        false,
    )
    .unwrap();
    let archive = search_and_archive_pass_with_sleep(
        &settings,
        &db.db_path,
        Some(&client),
        false,
        Some(&stop),
        false,
    )
    .unwrap();
    assert_eq!(trash.status, SearchScanStatus::Stopped);
    assert_eq!(archive.status, SearchScanStatus::Stopped);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);
    assert!(backend.trashed.lock().unwrap().is_empty());
    assert!(backend.archived.lock().unwrap().is_empty());
    assert!(db.read_view().has_uploaded_dedup_key("dk1").unwrap());
}

#[test]
fn search_apply_stop_keeps_committed_batches_and_rechecks_remote_matches() {
    use w2g_gphotos::search::{RpcBudget, SEARCH_RPC_LIMIT};

    for archive in [false, true] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        let keys = (0..51).map(bulk_search_key).collect::<Vec<_>>();
        record_bulk_search_fixture(&db, &keys);
        let (backend, client) = search_fixture_backend(KeywordFixture::BulkMatches);
        let stop = Arc::new(StopEvent::new());
        *backend.stop_on_fixture_event.lock().unwrap() = Some(Arc::clone(&stop));
        let ledger = if archive {
            &backend.archived
        } else {
            &backend.trashed
        };

        let run = |event: &StopEvent| {
            let (success, report) = if archive {
                let summary = search_and_archive_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&client),
                    false,
                    Some(event),
                    false,
                )
                .unwrap();
                (summary.is_successful(), serde_json::to_value(summary))
            } else {
                let summary = search_and_trash_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&client),
                    false,
                    Some(event),
                    false,
                )
                .unwrap();
                (summary.is_successful(), serde_json::to_value(summary))
            };
            (success, report.unwrap())
        };
        let metric = if archive { "archived" } else { "trashed" };

        // This plan needs two search pages. The first mutation starts
        // with no search quota left, then requests a stop between batches.
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 2);
        let (successful, stopped) = run(&stop);
        let mut budget = RpcBudget::default_at(Some(dir.path().join(".search_rpc_budget.json")));
        assert_eq!(budget.remaining(), 0);
        assert!(stop.is_set());
        assert_eq!(stopped["status"], "complete");
        assert_eq!(stopped["matched"], 51);
        assert_eq!(stopped[metric], 50);
        assert_eq!(stopped["failed"], 0);
        assert_eq!(ledger.lock().unwrap().as_slice(), &keys[..50]);
        assert_search_apply_notes(&db, &keys, 50, archive);
        assert!(!successful, "the apply did not complete: {stopped}");
        assert_eq!(stopped["not_completed"], 1);
        assert_eq!(stopped["source_results"][0]["label"], "poster");
        assert_eq!(stopped["source_results"][0]["applied"], 50);
        assert_eq!(stopped["source_results"][0]["not_completed"], 1);

        // Model enough earlier search calls aging out for the next plan.
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 2);
        ledger.lock().unwrap().clear();
        let retry_stop = Arc::new(StopEvent::new());
        // The mock still returns all 51 keys. Trash resends all of them; Archive
        // skips its 50 saved notes. A stop on the last batch is not a partial apply.
        if archive {
            *backend.stop_on_fixture_event.lock().unwrap() = Some(Arc::clone(&retry_stop));
        }
        let (successful, retried) = run(&retry_stop);
        assert_eq!(retry_stop.is_set(), archive);
        assert!(successful, "the retry completed: {retried}");
        assert_eq!(retried["status"], "complete");
        let expected = if archive { &keys[50..] } else { &keys[..] };
        assert_eq!(retried["matched"], expected.len());
        assert_eq!(retried[metric], expected.len());
        let source = &retried["source_results"][0];
        assert_eq!(source["skipped_local_trashed"], 0);
        assert_eq!(source["already_archived"], if archive { 50 } else { 0 });
        assert_eq!(source["skipped_untracked"], 0);
        assert_eq!(source["skipped_other_status"], 0);
        assert!(retried.get("not_completed").is_none());
        assert_eq!(ledger.lock().unwrap().as_slice(), expected);
        assert_search_apply_notes(&db, &keys, 51, archive);
        assert!(if archive {
            backend.trashed.lock().unwrap().is_empty()
        } else {
            backend.archived.lock().unwrap().is_empty()
        });
    }
}

#[test]
fn per_keyword_reports_share_settled_and_failed_targets_without_double_mutation() {
    use w2g_sync::maint::search_trash::SearchSourceStatus;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [
        ("Aster Vale".to_owned(), KeywordScope::All),
        ("Bảo Lam".to_owned(), KeywordScope::All),
    ]
    .into();
    let keys = (0..51).map(bulk_search_key).collect::<Vec<_>>();
    record_bulk_search_fixture(&db, &keys);
    let (backend, client) = search_fixture_backend(KeywordFixture::BulkLastBatchFailure);
    let run = |dry_run| {
        search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            dry_run,
            None,
            false,
        )
        .unwrap()
    };

    let preview = run(true);
    assert_eq!(
        (preview.matched, preview.trashed, preview.failed),
        (51, 0, 0)
    );
    assert!(
        preview
            .source_results
            .iter()
            .all(|s| s.found == 51 && s.eligible == 51 && s.applied == 0)
    );
    assert!(backend.trashed.lock().unwrap().is_empty());
    set_recent_budget_usage(dir.path(), 0);

    let result = run(false);
    assert_eq!((result.matched, result.trashed, result.failed), (51, 50, 1));
    assert!(!result.is_successful());
    assert!(result.not_completed.is_none());
    assert_eq!(result.source_results.len(), 2);
    for (source, name) in result.source_results.iter().zip(["Aster Vale", "Bảo Lam"]) {
        assert_eq!(source.label, name);
        assert_eq!(source.status, SearchSourceStatus::Planned);
        assert_eq!(
            (source.found, source.uploaded, source.eligible),
            (51, 51, 51)
        );
        assert_eq!(
            (source.applied, source.failed, source.not_completed),
            (50, 1, 0)
        );
    }
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &keys[..50]);
    assert!(db.read_view().has_uploaded_dedup_key(&keys[50]).unwrap());
    assert!(!db.read_view().has_uploaded_dedup_key(&keys[0]).unwrap());
}

fn assert_search_apply_notes(db: &SyncDatabase, keys: &[String], applied: usize, archive: bool) {
    let ro = db.read_view();
    let notes = ro.uploaded_notes_for_dedup_keys(keys).unwrap();
    if archive {
        let note = r#"cleanup:archive:v1:["search:poster"]"#;
        assert_eq!(notes.len(), keys.len());
        for key in &keys[..applied] {
            assert_eq!(notes[key].as_deref(), Some(note));
        }
    } else {
        let mut trashed = ro
            .trashed_dedup_keys_with_note(&format_trash_note("poster"))
            .unwrap();
        trashed.sort_unstable();
        assert_eq!(trashed, keys[..applied]);
        assert_eq!(notes.len(), keys.len() - applied);
    }
    for key in &keys[applied..] {
        assert_eq!(notes[key], None);
    }
}

#[test]
fn search_budget_distinguishes_empty_deferred_and_partial_then_retries_safely() {
    use w2g_gphotos::search::SEARCH_RPC_LIMIT;
    use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Deferred, Partial};

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
    settings.search_trash_cli_albums = Some((Some(vec!["FixtureAlbum".to_owned()]), vec![]));
    record_budget_fixture(&db, "unrelated", "fixture-key-outside-results");
    let (backend, client) = budget_fixture_backend();
    let run = |dry_run| {
        search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            dry_run,
            None,
            false,
        )
        .unwrap()
    };

    // Both source kinds really ran; the only tracked row did not match.
    let empty = run(false);
    assert_scan(&empty, Complete, (2, 0, 0));
    assert_eq!(empty.source_results.len(), 2);
    assert!(empty.source_results.iter().all(|source| source.status
        == w2g_sync::maint::search_trash::SearchSourceStatus::Planned
        && source.eligible == 0
        && source.applied == 0));
    assert_eq!(empty.required_pages_read, 3);
    let calls = backend.search_calls.load(Ordering::SeqCst);
    assert_eq!(calls, 3);

    record_budget_fixture(&db, "tracked", "dk-a");
    set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT);
    let deferred = run(false);
    assert_scan(&deferred, Deferred, (0, 0, 0));
    assert_eq!(deferred.required_pages_read, 0);
    assert!(deferred.source_results.iter().all(
        |source| source.status == w2g_sync::maint::search_trash::SearchSourceStatus::Incomplete
    ));
    assert_eq!(
        serde_json::to_value(&deferred).unwrap()["status"],
        "deferred"
    );
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls);
    assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());

    // A single remaining request sees one known photo, but the scan can't
    // obtain the other keyword class or Collection. Preview and apply agree.
    for dry_run in [true, false] {
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 1);
        let partial = run(dry_run);
        assert_scan(&partial, Partial, (1, 1, 0));
        assert_eq!(partial.required_pages_read, 1);
        assert_eq!(
            partial.source_results[0].status,
            w2g_sync::maint::search_trash::SearchSourceStatus::ObservedOnly
        );
        assert_eq!(partial.source_results[0].eligible, 1);
        assert_eq!(partial.source_results[0].applied, 0);
        assert_eq!(
            partial.source_results[1].status,
            w2g_sync::maint::search_trash::SearchSourceStatus::Incomplete
        );
        assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
        assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
    }
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls + 2);
    assert_eq!(*backend.archived.lock().unwrap(), Vec::<String>::new());

    // Resume from released mock quota; both notes are present on the only
    // committed key, so either source can preview a recovery.
    set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 3);
    let complete = run(false);
    assert_scan(&complete, Complete, (2, 1, 1));
    assert!(
        complete
            .source_results
            .iter()
            .all(|source| source.eligible == 1 && source.applied == 1)
    );
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
    assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
    assert!(
        db.read_view()
            .has_uploaded_dedup_key("fixture-key-outside-results")
            .unwrap()
    );
    assert_eq!(
        restore_test_source(&settings, &client, "search:poster", true).unwrap(),
        1
    );
    assert_eq!(
        restore_test_source(
            &settings,
            &client,
            "collection:Screenshots & recordings",
            true
        )
        .unwrap(),
        1
    );

    // The matching album owner remains in scope when Search still returns the key.
    set_recent_budget_usage(dir.path(), 0);
    assert_scan(&run(false), Complete, (2, 1, 1));
    assert_eq!(
        backend.trashed.lock().unwrap().as_slice(),
        &["dk-a", "dk-a"]
    );
}

#[test]
fn missing_collection_reports_failure_but_keeps_completed_keyword_archive() {
    use w2g_sync::maint::search_trash::SearchScanStatus::Unavailable;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = vec!["Missing fixture collection".to_owned()];
    record_budget_fixture(&db, "tracked", "dk-a");
    let (backend, client) = budget_fixture_backend();
    let result = search_and_archive_pass_with_sleep(
        &settings,
        &db.db_path,
        Some(&client),
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(result.status, Unavailable);
    assert_eq!(
        (result.sources_checked, result.matched, result.archived),
        (1, 1, 1)
    );
    assert_eq!(
        result.unavailable_collections,
        ["Missing fixture collection"]
    );
    assert!(!result.is_successful());
    assert_eq!(backend.archived.lock().unwrap().as_slice(), &["dk-a"]);
    assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
    let notes = db
        .read_view()
        .uploaded_notes_for_dedup_keys(&["dk-a"])
        .unwrap();
    assert!(notes["dk-a"].is_some());
}

#[test]
fn invalid_required_search_reply_never_applies_observed_matches() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    record_budget_fixture(&db, "tracked", "dk-a");
    for (case, expected) in [
        (KeywordFixture::TimeoutAfterFirst, "fixture timeout"),
        (
            KeywordFixture::MalformedAfterFirst,
            "did not return a JSPB response array",
        ),
    ] {
        let (backend, client) = search_fixture_backend(case);
        let err = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            None,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert!(backend.search_calls.load(Ordering::SeqCst) >= 2);
        assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
        assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
    }
}

#[test]
fn repeated_keyword_cursor_blocks_required_scan_but_not_optional_deepening() {
    use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Stalled};

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    record_budget_fixture(&db, "tracked", "dk-a");
    let (backend, client) = search_fixture_backend(KeywordFixture::RepeatedCursor);
    let run = |settings: &Settings, dry_run| {
        search_and_trash_pass_with_sleep(settings, &db.db_path, Some(&client), dry_run, None, false)
            .unwrap()
    };

    let optional = run(&settings, true);
    assert_eq!(optional.status, Complete);
    assert_eq!(optional.matched, 4);
    assert_eq!(backend.search_calls.swap(0, Ordering::SeqCst), 3);

    // An explicit one-run CLI scope makes deeper keyword pages required, not merely optional.
    settings.search_trash_cli_albums = Some((Some(vec!["FixtureAlbum".into()]), vec![]));
    let stalled = run(&settings, false);
    assert_scan(&stalled, Stalled, (1, 1, 0));
    assert_eq!(stalled.required_pages_read, 2);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 2);
    assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
    assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());

    // A finished collection must not authorize the stalled keyword's other matches.
    record_budget_fixture(&db, "collection", "dk-b");
    settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
    let mixed = run(&settings, false);
    assert_scan(&mixed, Stalled, (2, 1, 1));
    assert_eq!(mixed.completed_sources, 1);
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-b"]);
    assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
    assert_eq!(
        restore_test_source(&settings, &client, "search:poster", true).unwrap(),
        0
    );
}

#[test]
fn required_search_continues_past_duplicate_or_empty_pages_with_a_new_cursor() {
    use w2g_gphotos::search::SEARCH_RPC_LIMIT;
    use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Partial};

    for mode in [
        KeywordFixture::AdvancingDuplicate,
        KeywordFixture::AdvancingEmpty,
    ] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords =
            [("poster".into(), keyword_scope(Some(&["FixtureAlbum"]), &[]))].into();
        record_search_items(&db, [("first", "dk-a"), ("later", "dk-b")]);
        let (backend, client) = search_fixture_backend(mode);
        let run = || {
            search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                false,
                None,
                false,
            )
            .unwrap()
        };

        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 2);
        let partial = run();
        assert_scan(&partial, Partial, (1, 1, 0));
        assert_eq!(partial.required_pages_read, 2);
        assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
        assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        assert!(db.read_view().has_uploaded_dedup_key("dk-b").unwrap());

        set_recent_budget_usage(dir.path(), 0);
        let complete = run();
        assert_scan(&complete, Complete, (1, 2, 2));
        assert_eq!(complete.required_pages_read, 4);
        let mut written = backend.trashed.lock().unwrap().clone();
        written.sort_unstable();
        assert_eq!(written, ["dk-a", "dk-b"]);
        assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        assert!(!db.read_view().has_uploaded_dedup_key("dk-b").unwrap());
    }
}

#[test]
fn sparse_collection_retry_finishes_before_optional_pages_and_keeps_both_sources() {
    use w2g_gphotos::search::SEARCH_RPC_LIMIT;
    use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Partial};

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = vec![
        "Screenshots & recordings".to_owned(),
        "Fixture Docs".to_owned(),
    ];
    record_search_items(&db, OVERLAPPING_SEARCH_ITEMS);

    let (backend, client) = search_fixture_backend(KeywordFixture::EmptyCollectionThenMatch);

    // Preview can still plan the two keyword matches if quota runs out mid-collection.
    set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 4);
    let partial =
        search_and_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), true, None, false)
            .unwrap();
    assert_scan(&partial, Partial, (2, 2, 0));
    assert_eq!(partial.completed_sources, 1);
    assert_eq!(partial.required_pages_read, 4);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 4);
    assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
    assert!(db.read_view().has_uploaded_dedup_key("dk-overlap").unwrap());

    // Exactly enough for both keyword classes, four sparse pages and the second collection.
    backend.search_calls.store(0, Ordering::SeqCst);
    set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 7);
    let summary =
        search_and_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), false, None, false)
            .unwrap();
    assert_scan(&summary, Complete, (3, 4, 4));
    assert_eq!(summary.required_pages_read, 7);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 7);
    let mut trashed = backend.trashed.lock().unwrap().clone();
    trashed.sort_unstable();
    assert_eq!(trashed, ["dk-a", "dk-b", "dk-col-only", "dk-overlap"]);
    for key in ["dk-a", "dk-b", "dk-col-only", "dk-overlap"] {
        assert!(!db.read_view().has_uploaded_dedup_key(key).unwrap());
    }
    // Restoring by either source matches `dk-overlap`, proving both provenances were stored.
    assert_eq!(
        restore_test_source(&settings, &client, "search:poster", true).unwrap(),
        2
    );
    assert_eq!(
        restore_test_source(
            &settings,
            &client,
            "collection:Screenshots & recordings",
            true
        )
        .unwrap(),
        2
    );
    assert_eq!(
        restore_test_source(&settings, &client, "collection:Fixture Docs", true).unwrap(),
        1
    );
}
