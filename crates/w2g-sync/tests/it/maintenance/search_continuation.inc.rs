#[test]
fn scheduled_search_shares_one_budget_and_rations_empty_collection_pages() {
    use w2g_gphotos::search::{RpcBudget, SEARCH_RPC_LIMIT, SEARCH_RPC_WINDOW_SEC};
    use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Partial};

    assert_eq!((SEARCH_RPC_LIMIT, SEARCH_RPC_WINDOW_SEC), (55, 2700.0));
    for available in [2, 4, 7, 8, 55] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.scheduled_search_allow_all_albums = true;
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec![
            "Screenshots & recordings".to_owned(),
            "Fixture Docs".to_owned(),
        ];
        record_budget_fixture(&db, "keyword", "dk-a");
        record_budget_fixture(&db, "second-collection", "dk-b");
        let (backend, client) = search_fixture_backend(KeywordFixture::EndlessEmptyCollection);
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - available);
        let result = auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), None, false)
            .unwrap()
            .search;
        let calls = available.min(8);
        assert_eq!(result.required_pages_read, calls);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls);
        let mut budget = RpcBudget::default_at(Some(dir.path().join(".search_rpc_budget.json")));
        assert_eq!(budget.remaining(), available - calls);
        if available >= 7 {
            assert_eq!(result.capped_collections, ["Screenshots & recordings"]);
        } else {
            assert_eq!(result.capped_collections, Vec::<String>::new());
        }
        if available >= 8 {
            assert_scan(&result, Complete, (3, 2, 2));
            assert_eq!(
                backend.trashed.lock().unwrap().as_slice(),
                &["dk-a", "dk-b"]
            );
        } else {
            assert_eq!(result.status, Partial);
            assert!(!result.is_successful());
            assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
        }
        assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        assert_eq!(
            db.read_view().has_uploaded_dedup_key("dk-b").unwrap(),
            available < 8
        );
    }
}

#[test]
fn collection_auth_failure_cancels_changes_and_throttling_stops_further_reads() {
    use w2g_sync::maint::search_trash::SearchScanStatus::Partial;
    for status in [403, 429] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec![
            "Screenshots & recordings".to_owned(),
            "Fixture Docs".to_owned(),
        ];
        record_budget_fixture(&db, "keyword", "dk-a");
        let (backend, client) = search_fixture_backend(KeywordFixture::CollectionHttp(status));
        let result = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            None,
            false,
        );
        if status == 403 {
            assert!(result.unwrap_err().is_google_auth_expired());
            assert_eq!(backend.search_calls.load(Ordering::SeqCst), 4);
            assert!(backend.trashed.lock().unwrap().is_empty());
        } else {
            let result = result.unwrap();
            assert_scan(&result, Partial, (2, 1, 1));
            assert_eq!(result.required_pages_read, 3);
            assert_eq!(result.unavailable_collections, Vec::<String>::new());
            // Two keyword reads, one empty collection page and three throttled attempts.
            assert_eq!(backend.search_calls.load(Ordering::SeqCst), 6);
            assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
        }
    }
}

#[test]
fn collection_read_failures_skip_only_the_broken_collection() {
    use w2g_sync::maint::search_trash::SearchScanStatus::{Stalled, Unavailable};

    for (fixture, status, calls) in [
        (KeywordFixture::CollectionCursorCycle, Stalled, 6),
        (KeywordFixture::UnusableCollectionRows, Unavailable, 4),
        (KeywordFixture::CollectionHttp(400), Unavailable, 5),
    ] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec![
            "Screenshots & recordings".to_owned(),
            "Fixture Docs".to_owned(),
        ];
        record_budget_fixture(&db, "kw-item", "dk-a");
        record_budget_fixture(&db, "overlap-item", "dk-overlap");
        record_budget_fixture(&db, "other-collection", "dk-b");
        let (backend, client) = search_fixture_backend(fixture);
        let result = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            None,
            false,
        )
        .unwrap();
        let checked = if fixture == KeywordFixture::UnusableCollectionRows {
            2
        } else {
            3
        };
        assert_scan(&result, status, (checked, 3, 3));
        assert_eq!(result.completed_sources, 2);
        assert_eq!(
            result.required_pages_read,
            if status == Stalled { calls } else { calls - 1 }
        );
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls);
        assert_eq!(
            backend.trashed.lock().unwrap().as_slice(),
            &["dk-a", "dk-overlap", "dk-b"]
        );
        assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        assert!(!db.read_view().has_uploaded_dedup_key("dk-b").unwrap());
    }
}

#[test]
fn optional_read_failures_preserve_completed_sources_or_cancel_explicitly() {
    use w2g_gphotos::search::SEARCH_RPC_LIMIT;
    use w2g_sync::maint::search_trash::SearchScanStatus::Complete;

    for (mode, available, expected_attempts) in [
        (KeywordFixture::OptionalHttp(429), 7, 7),
        (KeywordFixture::OptionalHttp(429), 11, 9),
        (KeywordFixture::OptionalHttp(400), 11, 7),
        (KeywordFixture::OptionalHttp(401), 11, 7),
        (KeywordFixture::OptionalAborted, 11, 7),
    ] {
        for dry_run in [true, false] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            settings.search_trash.collections = vec![
                "Screenshots & recordings".to_owned(),
                "Fixture Docs".to_owned(),
            ];
            record_budget_fixture(&db, "kw-item", "dk-a");
            record_budget_fixture(&db, "overlap-item", "dk-overlap");
            record_budget_fixture(&db, "col-only-item", "dk-col-only");
            record_budget_fixture(&db, "second-col-item", "dk-b");

            let (backend, client) = search_fixture_backend(mode);
            let stop = Arc::new(StopEvent::new());
            if mode == KeywordFixture::OptionalAborted {
                *backend.stop_on_fixture_event.lock().unwrap() = Some(Arc::clone(&stop));
            }
            set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - available);
            let result = search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                dry_run,
                Some(&stop),
                false,
            );
            assert_eq!(
                backend.search_calls.load(Ordering::SeqCst),
                expected_attempts
            );
            if mode == KeywordFixture::OptionalHttp(401) {
                assert!(result.unwrap_err().is_google_auth_expired());
            } else if mode == KeywordFixture::OptionalAborted {
                let summary = result.unwrap();
                assert_eq!(
                    summary.status,
                    w2g_sync::maint::search_trash::SearchScanStatus::Stopped
                );
                assert!(!summary.is_successful());
            } else {
                let summary = result.unwrap();
                assert_scan(&summary, Complete, (3, 4, if dry_run { 0 } else { 4 }));
                assert_eq!(summary.completed_sources, 3);
                assert_eq!(summary.required_pages_read, 6);
                if !dry_run {
                    let mut trashed = backend.trashed.lock().unwrap().clone();
                    trashed.sort_unstable();
                    assert_eq!(trashed, ["dk-a", "dk-b", "dk-col-only", "dk-overlap"]);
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
                        restore_test_source(&settings, &client, "collection:Fixture Docs", true)
                            .unwrap(),
                        1
                    );
                    continue;
                }
            }
            assert!(backend.trashed.lock().unwrap().is_empty());
            for key in ["dk-a", "dk-b", "dk-col-only", "dk-overlap"] {
                assert!(db.read_view().has_uploaded_dedup_key(key).unwrap());
            }
        }
    }
}

#[test]
fn catalog_throttle_stops_further_reads_and_keeps_the_completed_keyword() {
    use w2g_sync::maint::search_trash::SearchScanStatus::Partial;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = ["Missing A", "Missing B", "Screenshots & recordings"]
        .map(str::to_owned)
        .into();
    record_budget_fixture(&db, "keyword", "dk-a");
    let (backend, client) = search_fixture_backend(KeywordFixture::CatalogThrottled);
    let result =
        search_and_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), false, None, false)
            .unwrap();
    assert_scan(&result, Partial, (1, 1, 1));
    assert_eq!(result.completed_sources, 1);
    assert_eq!(result.required_pages_read, 2);
    // Two keyword classes, then exactly one exhausted catalog request; no second
    // lookup, recognized-collection page, or optional keyword continuation.
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 3);
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
    assert_eq!(
        restore_test_source(&settings, &client, "search:poster", true).unwrap(),
        1
    );
}

#[test]
fn malformed_required_keyword_does_not_prevent_an_independent_collection() {
    use w2g_sync::maint::search_trash::SearchScanStatus::Unavailable;
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
    record_budget_fixture(&db, "keyword", "dk-a");
    record_budget_fixture(&db, "collection", "dk-b");
    let (backend, client) = search_fixture_backend(KeywordFixture::MalformedAfterFirst);
    let result =
        search_and_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), false, None, false)
            .unwrap();
    assert_scan(&result, Unavailable, (2, 1, 1));
    assert_eq!(result.completed_sources, 1);
    assert_eq!(result.required_pages_read, 2);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 3);
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-b"]);
    assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
    assert_eq!(
        restore_test_source(&settings, &client, "search:poster", true).unwrap(),
        0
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
}

#[test]
fn scheduled_cleanup_reports_search_changes_before_archive_login_failed() {
    use w2g_core::config_profiles::ScheduledCleanup;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.scheduled_cleanup = ScheduledCleanup::Both;
    settings.search_trash.scheduled_archive_allow_all_albums = true;
    settings.search_trash.scheduled_search_allow_all_albums = true;
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    record_budget_fixture(&db, "keyword", "dk1");
    let backend = Arc::new(MockFeMaintenanceBackend {
        expired_archive_login: true,
        ..Default::default()
    });
    let client = mock_gp_client(&backend);
    let result =
        auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), None, false).unwrap_err();

    assert!(result.is_google_auth_expired());
    assert!(matches!(
        result,
        w2g_sync::maint::MaintError::ApplyIncomplete { applied: 1, .. }
    ));
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk1"]);
    assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 1);
    assert!(!db.read_view().has_uploaded_dedup_key("dk1").unwrap());
}

#[test]
fn scheduled_both_applies_only_authorized_archive_when_search_is_quota_blocked() {
    use w2g_core::config_profiles::ScheduledCleanup;
    use w2g_gphotos::search::SEARCH_RPC_LIMIT;
    use w2g_sync::maint::search_trash::SearchScanStatus::{Deferred, Partial};

    for (available, status) in [(0, Deferred), (1, Partial)] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.scheduled_cleanup = ScheduledCleanup::Both;
        settings.search_trash.scheduled_archive_allow_all_albums = true;
        settings.search_trash.scheduled_search_allow_all_albums = true;
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        record_budget_fixture(&db, "keyword", "dk1");
        record_budget_fixture(&db, "archive", "fixture-archive-only");
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - available);
        let backend = Arc::new(MockFeMaintenanceBackend {
            archive_keys: Mutex::new(vec!["fixture-archive-only".to_owned()]),
            ..Default::default()
        });
        let rpc: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let client = GPhotosClient::with_backend("auth=mock", rpc).with_retry_sleeps(false);
        let result =
            auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), None, false).unwrap();
        assert_scan(&result.search, status, (available, available, 0));
        assert_eq!(result.archive.trashed, 1);
        assert!(result.has_failures());
        assert_eq!(
            backend.trashed.lock().unwrap().as_slice(),
            &["fixture-archive-only"]
        );
        assert_eq!(
            *backend.archived.lock().unwrap(),
            Vec::<(Vec<String>, bool)>::new()
        );
        let notes = db
            .read_view()
            .uploaded_notes_for_dedup_keys(&["dk1"])
            .unwrap();
        assert_eq!(notes["dk1"], None);
        assert!(
            !db.read_view()
                .has_uploaded_dedup_key("fixture-archive-only")
                .unwrap()
        );
    }
}
