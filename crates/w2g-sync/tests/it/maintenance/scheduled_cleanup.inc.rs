#[derive(Default)]
struct PaginatedAutoTrashBackend {
    search_calls: AtomicUsize,
    archive_calls: AtomicUsize,
    trashed: Mutex<Vec<String>>,
}

impl RpcBackend for PaginatedAutoTrashBackend {
    fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
        Ok(None)
    }
    fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
        Err(RpcError::Other(
            "unexpected upload_file in test mock".to_owned(),
        ))
    }
    fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
        Err(RpcError::Other(
            "unexpected commit_upload in test mock".to_owned(),
        ))
    }
    fn commit_uploads(
        &self,
        _: &[CommitItem],
        _: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        Err(RpcError::Other(
            "unexpected commit_uploads in test mock".to_owned(),
        ))
    }
    fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
        Err(RpcError::Other(
            "unexpected create_album in test mock".to_owned(),
        ))
    }
    fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
        Err(RpcError::Other(
            "unexpected add_media_to_album in test mock".to_owned(),
        ))
    }
    fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }
    fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }
    fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
        Ok(())
    }
    fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        self.trashed
            .lock()
            .unwrap()
            .extend(dedup_keys.iter().cloned());
        Ok(())
    }
    fn search_items_jspb(&self, args: &Value) -> Result<Value, RpcError> {
        self.search_calls.fetch_add(1, Ordering::SeqCst);
        if args[6].as_i64() != Some(1) {
            return Ok(json!([[], Value::Null]));
        }
        match args[2].as_str() {
            None => Ok(json!([[["id-1", null, null, "dk-excl"]], "p2"])),
            Some("p2") => Ok(json!([[["id-2", null, null, "dk-target"]], Value::Null])),
            _ => Ok(json!([[], Value::Null])),
        }
    }
    fn search_items_proto(&self, _: &[u8]) -> Result<Vec<u8>, RpcError> {
        Ok(Vec::new())
    }
    fn get_user_trash_page(&self, _: Option<&str>) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn restore_remote_media_from_trash(&self, _: &[String]) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_archived(&self, _: &[String], _: bool) -> Result<(), RpcError> {
        Ok(())
    }
    fn get_user_archive_page(&self, token: Option<&str>, _: usize) -> Result<Value, RpcError> {
        self.archive_calls.fetch_add(1, Ordering::SeqCst);
        if token.is_none() {
            Ok(json!([[["id-arch", null, null, "dk-arch"]], Value::Null]))
        } else {
            Ok(json!([[], Value::Null]))
        }
    }
    fn get_collection_page(&self, _: &str, _: &str) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn set_collection_cover(&self, _: &str, _: &str, _: &str, _: &str) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn reorder_collection_by_timestamp(&self, _: &str, _: bool) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
}

#[test]
fn scheduled_cleanup_reports_stop_only_when_a_scope_can_run() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let mut settings = Settings::with_defaults(Vec::new(), db_path.clone());
    settings.app_home = dir.path().to_path_buf();
    settings.search_trash.keywords = [(r#""MENU""#.to_owned(), KeywordScope::All)].into();
    settings.search_trash.include_albums = Some(Vec::new());
    let backend = Arc::new(PaginatedAutoTrashBackend::default());
    let rpc: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", rpc);

    let stop = StopEvent::new();
    stop.set();
    let empty =
        auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), Some(&stop), false).unwrap();
    assert!(!empty.has_failures());
    assert_eq!(empty.search.trashed, 0);

    settings.search_trash.include_albums = Some(vec!["AlbTarget".to_owned()]);
    let stopped = auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), Some(&stop), false);
    assert!(matches!(
        stopped,
        Err(w2g_sync::maint::MaintError::ScheduledCleanupStoppedBeforeScan)
    ));
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);
    assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 0);
    assert!(backend.trashed.lock().unwrap().is_empty());
    assert!(!db_path.exists());
}

#[test]
fn scheduled_search_requires_scope_and_never_sweeps_archive() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.app_home = dir.path().to_path_buf();
    let db_path = db.db_path.clone();

    for (uid, pid, alb, dk) in [
        ("u1", "pid-excl", "AlbProtected", "dk-excl"),
        ("u2", "pid-tgt", "AlbTarget", "dk-target"),
        ("u3", "pid-arch", "AlbTarget", "dk-arch"),
    ] {
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["p1".to_owned()],
                &[make_uploaded_dedup_photo(pid, "p1", dk)],
                Some(alb),
                &[PostRecord::new("p1")],
            )
            .unwrap();
    }
    drop(db);

    let backend = Arc::new(PaginatedAutoTrashBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    // Unscoped keyword deepens past page 1 with leftover budget, finding `dk-target` on page 2.
    settings.search_trash.keywords = [("\"MENU\"".to_owned(), KeywordScope::All)].into();
    let unscoped =
        search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
            .unwrap();
    assert_eq!(unscoped.matched, 2);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 3);

    // A keyword with an `only` list walks page 2 and finds `dk-target`.
    settings.search_trash.keywords["\"MENU\""] = KeywordScope::Filtered {
        only: Some(vec!["AlbTarget".to_owned()]),
        except: vec![],
    };
    let scoped_inc =
        search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
            .unwrap();
    assert_eq!(scoped_inc.matched, 1);
    assert_eq!(scoped_inc.skipped_excluded, 1);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 6);

    // An explicit empty include list disables scheduled Search even with broad opt-in.
    settings.search_trash.scheduled_search_allow_all_albums = true;
    settings.search_trash.keywords["\"MENU\""] = KeywordScope::All;
    settings.search_trash.include_albums = Some(Vec::new());
    let empty = auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
    assert!(!empty.has_failures());
    assert_eq!(empty.search.trashed, 0);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 6);

    // With explicit broad opt-in and no include list, Search still honors keyword exclusions.
    settings.search_trash.include_albums = None;
    settings.search_trash.keywords["\"MENU\""] = KeywordScope::Filtered {
        only: None,
        except: vec!["AlbProtected".to_owned()],
    };
    let auto_sum = auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
    assert_eq!(auto_sum.search.matched, 1);
    assert_eq!(auto_sum.search.trashed, 1);
    assert_eq!(auto_sum.search.skipped_excluded, 1);
    assert_eq!(auto_sum.archive.trashed, 0);
    assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 0);
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-target"]);

    let archive = archive_to_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(archive.trashed, 1);
    assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *backend.trashed.lock().unwrap(),
        vec!["dk-target".to_owned(), "dk-arch".to_owned()]
    );
}

#[test]
fn scheduled_search_keeps_unscoped_keywords_off_until_explicit_opt_in() {
    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(dir.path(), vec![]);
    let config = dir.path().join("config.toml");
    let db_path = db.db_path.clone();
    for (uid, pid, album, key) in [
        ("u1", "target", "Album A", "dk-target"),
        ("u2", "untouched", "Album B", "dk-excl"),
    ] {
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[pid],
                &[make_uploaded_dedup_photo(pid, pid, key)],
                Some(album),
                &[PostRecord::new(pid)],
            )
            .unwrap();
    }
    drop(db);

    let backend = Arc::new(PaginatedAutoTrashBackend::default());
    let rpc: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", rpc);
    let args = LoadSettingsArgs {
        config: config.clone(),
        db: db_path,
        maintenance: true,
        ..Default::default()
    };
    let store = MemoryCredentialStore::default();
    let run = |consent: &str| {
        std::fs::write(
            &config,
            format!(
                "[desktop]\nauto_trash_enabled = true\n[search_trash]\n{consent}\
                 [search_trash.keywords]\nposter = {{ only = [\"Album A\"] }}\nmenu = \"all\""
            ),
        )
        .unwrap();
        let settings = load_settings_with_albums_and_store(&args, dir.path(), &[], &store).unwrap();
        let scope = settings.search_trash.search_scope_summary();
        let report =
            auto_trash_pass_with_sleep(&settings, &settings.db_path, Some(&gp), None, false)
                .unwrap();
        assert_eq!(report.search.trashed, 1);
        assert_eq!(report.archive.trashed, 0);
        (
            scope.active_sources,
            scope.unrestricted_search_sources,
            report.search.sources_checked,
        )
    };

    assert_eq!(run(""), (1, 0, 1));
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-target"]);
    assert!(
        w2g_db::ReadOnlyDb::open(&args.db)
            .unwrap()
            .has_uploaded_dedup_key("dk-excl")
            .unwrap()
    );

    // A separately opted-in, reloaded configuration can include the unfiltered keyword.
    assert_eq!(run("scheduled_search_allow_all_albums = true\n"), (2, 1, 2));
    assert_eq!(
        backend.trashed.lock().unwrap().as_slice(),
        &["dk-target", "dk-excl"]
    );
    assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn scheduled_both_and_archive_only_report_totals_and_respect_shared_owners() {
    use w2g_core::config_profiles::ScheduledCleanup;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.app_home = dir.path().to_path_buf();
    let db_path = db.db_path.clone();
    for (pid, key) in [("target", "dk-target"), ("archive", "dk-arch")] {
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &[pid],
                &[make_uploaded_dedup_photo(pid, pid, key)],
                Some("AlbTarget"),
                &[PostRecord::new(pid)],
            )
            .unwrap();
    }
    drop(db);
    let backend = Arc::new(PaginatedAutoTrashBackend {
        search_calls: AtomicUsize::new(0),
        archive_calls: AtomicUsize::new(0),
        trashed: Mutex::new(Vec::new()),
    });
    let rpc: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", rpc);
    settings.search_trash.keywords = [("\"MENU\"".to_owned(), KeywordScope::All)].into();
    settings.search_trash.include_albums = Some(vec!["AlbTarget".to_owned()]);
    settings.search_trash.scheduled_cleanup = ScheduledCleanup::Both;
    settings.search_trash.scheduled_archive_allow_all_albums = true;

    let report = auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
    assert_eq!((report.search.trashed, report.archive.trashed), (1, 1));
    assert_eq!(
        backend.trashed.lock().unwrap().as_slice(),
        &["dk-target", "dk-arch"]
    );
    let searches = backend.search_calls.load(Ordering::SeqCst);

    settings.search_trash.scheduled_cleanup = ScheduledCleanup::ArchiveToTrash;
    let report = auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
    assert_eq!(report.search.sources_checked, 0);
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), searches);
    assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 2);

    let db = SyncDatabase::open(&db_path).unwrap();
    db.photos
        .restore_trashed_by_dedup_keys_any_note(&["dk-target"])
        .unwrap();
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["shared"],
            &[make_uploaded_dedup_photo("shared", "shared", "dk-target")],
            Some("Outside scope"),
            &[PostRecord::new("shared")],
        )
        .unwrap();
    drop(db);
    settings.search_trash.scheduled_cleanup = ScheduledCleanup::SearchAndTrash;
    let protected =
        auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
    assert_eq!(protected.search.trashed, 0);
    assert_eq!(
        backend.trashed.lock().unwrap().as_slice(),
        &["dk-target", "dk-arch"]
    );
}

#[test]
fn stopped_archive_listing_is_not_a_successful_empty_scan() {
    use w2g_core::config_profiles::ScheduledCleanup;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.scheduled_cleanup = ScheduledCleanup::ArchiveToTrash;
    settings.search_trash.scheduled_archive_allow_all_albums = true;
    record_budget_fixture(&db, "archive-tracked", "archive-page-two");
    let stop = Arc::new(StopEvent::new());
    let backend = Arc::new(MockFeMaintenanceBackend {
        scripted_archive_pages: Mutex::new(
            [
                json!([[], "archive-page-two"]),
                json!([[["id-arch", null, null, "archive-page-two"]], null]),
            ]
            .into(),
        ),
        stop_after_archive_list: Mutex::new(Some(Arc::clone(&stop))),
        ..MockFeMaintenanceBackend::default()
    });
    let gp = mock_gp_client(&backend);
    let run = || {
        auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&gp), Some(&stop), false).unwrap()
    };

    let stopped = run();
    assert!(stop.is_set());
    assert!(stopped.archive.scan_stopped && stopped.has_failures());
    assert_eq!(stopped.archive.not_completed, None, "no plan was made");
    assert_eq!(backend.scripted_archive_pages.lock().unwrap().len(), 1);
    assert!(backend.trashed.lock().unwrap().is_empty());
    assert!(
        db.read_view()
            .has_uploaded_dedup_key("archive-page-two")
            .unwrap()
    );
    let stopped_json = serde_json::to_value(&stopped.archive).unwrap();
    assert_eq!(stopped_json["scan_stopped"], true);

    // The same stop on a terminal empty page does not leave an unread page.
    *backend.scripted_archive_pages.lock().unwrap() = [json!([[], null])].into();
    stop.clear();
    let complete = run();
    assert!(stop.is_set());
    assert!(!complete.archive.scan_stopped && !complete.has_failures());
    assert_archive_trash_counts(&complete.archive, 0, 0, 0);
    assert!(backend.scripted_archive_pages.lock().unwrap().is_empty());
    assert!(backend.trashed.lock().unwrap().is_empty());
    let complete_json = serde_json::to_value(&complete.archive).unwrap();
    assert!(complete_json.get("scan_stopped").is_none());
}

#[test]
fn scheduled_archive_to_trash_reports_partial_apply_after_stop() {
    use w2g_core::config_profiles::ScheduledCleanup;

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.scheduled_cleanup = ScheduledCleanup::ArchiveToTrash;
    settings.search_trash.scheduled_archive_allow_all_albums = true;
    let db_path = db.db_path.clone();

    let keys: Vec<_> = (0..51).map(|i| format!("archive-fixture-{i:02}")).collect();
    let photos: Vec<_> = keys
        .iter()
        .map(|key| make_uploaded_dedup_photo(key, "archive-post", key))
        .collect();
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["archive-post"],
            &photos,
            Some("Fixture Album"),
            &[PostRecord::new("archive-post")],
        )
        .unwrap();
    drop(db);

    let stop = Arc::new(StopEvent::new());
    let backend = Arc::new(MockFeMaintenanceBackend {
        archive_keys: Mutex::new(keys.clone()),
        stop_after_archive_list: Mutex::new(Some(Arc::clone(&stop))),
        stop_after_trash: Mutex::new(Some(Arc::clone(&stop))),
        ..MockFeMaintenanceBackend::default()
    });
    let gp = mock_gp_client(&backend);
    let run = || {
        auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), Some(stop.as_ref()), false)
            .unwrap()
    };
    let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    let trashed = || {
        ro.trashed_dedup_keys_with_note(MANUAL_ARCHIVE_TRASH_NOTE)
            .unwrap()
    };

    let stopped_before_first_batch = run();
    assert!(stop.is_set());
    assert_archive_trash_counts(&stopped_before_first_batch.archive, 51, 0, 0);
    assert_eq!(
        serde_json::to_value(&stopped_before_first_batch.archive).unwrap()["not_completed"],
        51
    );
    assert!(stopped_before_first_batch.has_failures());
    assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
    assert!(ro.has_uploaded_dedup_key(&keys[0]).unwrap());

    *backend.stop_after_archive_list.lock().unwrap() = None;
    stop.clear();
    let stopped = run();
    assert!(stop.is_set());
    assert_eq!(stopped.search.sources_checked, 0);
    assert_archive_trash_counts(&stopped.archive, 51, 50, 0);
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &keys[..50]);
    assert_eq!(trashed().as_slice(), &keys[..50]);
    assert!(ro.has_uploaded_dedup_key(&keys[50]).unwrap());

    // The fake Archive listing stays stale; the retry must act only on the untouched key.
    stop.clear();
    let resumed = run();
    assert!(stop.is_set());
    assert_archive_trash_counts(&resumed.archive, 1, 1, 0);
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), keys.as_slice());
    assert_eq!(trashed(), keys);
    assert!(!resumed.has_failures(), "the last planned batch settled");
    let resumed_report = serde_json::to_value(&resumed.archive).unwrap();
    assert!(resumed_report.get("not_completed").is_none());

    assert!(
        stopped.has_failures(),
        "scheduled cleanup must not report success with one archive item still unprocessed"
    );
    let stopped_report = serde_json::to_value(&stopped.archive).unwrap();
    assert_eq!(stopped_report["not_completed"], 1);
}

#[test]
fn search_trash_progress_tracks_decoded_pages_and_committed_batches() {
    use w2g_sync::maint::search_trash::{
        SearchTrashProgress::{Applying, PageRead},
        auto_trash_pass_with_progress, search_and_trash_pass_with_progress,
    };
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let path = db.db_path.clone();
    db.photos
        .record_batch_sync(
            "u",
            1,
            &["p"],
            &[make_uploaded_dedup_photo("pid", "p", "dk-target")],
            Some("Allowed"),
            &[PostRecord::new("p")],
        )
        .unwrap();
    settings.search_trash.keywords = [("MENU".into(), KeywordScope::All)].into();
    settings.search_trash.include_albums = Some(vec!["Allowed".into()]);
    let backend = Arc::new(PaginatedAutoTrashBackend::default());
    let rpc: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
    let client = GPhotosClient::with_backend("auth=mock", rpc);
    let mut events = Vec::new();
    let preview = search_and_trash_pass_with_progress(
        &settings,
        &path,
        Some(&client),
        true,
        None,
        false,
        &mut |e| events.push(e),
    )
    .unwrap();
    assert_eq!(preview.matched, 1);
    assert_eq!(events, vec![PageRead, PageRead, PageRead]);
    assert!(backend.trashed.lock().unwrap().is_empty());
    events.clear();
    let live =
        auto_trash_pass_with_progress(&settings, &path, Some(&client), None, false, &mut |e| {
            if let Applying { trashed, .. } = e {
                assert_eq!(trashed, backend.trashed.lock().unwrap().len());
                assert_eq!(
                    trashed != 0,
                    !db.photos
                        .trashed_dedup_keys_with_note("search:MENU")
                        .unwrap()
                        .is_empty()
                );
            }
            events.push(e);
        })
        .unwrap();
    assert_eq!(live.search.trashed, 1);
    assert_eq!(
        events,
        [
            PageRead,
            PageRead,
            PageRead,
            Applying {
                matched: 1,
                trashed: 0,
                failed: 0
            },
            Applying {
                matched: 1,
                trashed: 1,
                failed: 0
            }
        ]
    );
}
