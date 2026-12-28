fn assert_archive_trash_counts(
    result: &w2g_sync::maint::search_trash::ArchiveTrashSummary,
    matched_uploaded: usize,
    trashed: usize,
    failed: usize,
) {
    assert_eq!(result.matched_uploaded, matched_uploaded);
    assert_eq!(result.trashed, trashed);
    assert_eq!(result.failed, failed);
}

#[test]
fn search_and_archive_and_archive_to_trash_workflow() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.app_home = dir.path().to_path_buf();
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    let db_path = db.db_path.clone();

    // pid1 is matched by search "poster"; pid2 was manually archived by user in Google Photos UI.
    let mut p1 = PhotoRecord::new("pid1", "post1", PhotoStatus::Uploaded);
    p1.media_key = Some("mk1".to_owned());
    p1.dedup_key = Some("dk1".to_owned());
    let mut p2 = PhotoRecord::new("pid2", "post2", PhotoStatus::Uploaded);
    p2.media_key = Some("mk2".to_owned());
    p2.dedup_key = Some("dk-manual".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post1".to_owned(), "post2".to_owned()],
            &[p1, p2],
            Some("Alb"),
            &[PostRecord::new("post1"), PostRecord::new("post2")],
        )
        .unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    let arch_dry =
        search_and_archive_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
            .unwrap();
    assert_eq!(arch_dry.matched, 1);
    assert_eq!(arch_dry.archived, 0);
    assert!(backend.archived.lock().unwrap().is_empty());

    // Live search-and-archive records provenance without flipping status off uploaded.
    let arch_live =
        search_and_archive_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
            .unwrap();
    assert_eq!(arch_live.matched, 1);
    assert_eq!(arch_live.archived, 1);
    assert_eq!(
        *backend.archived.lock().unwrap(),
        vec![(vec!["dk1".to_owned()], true)]
    );
    let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    let notes = ro.uploaded_notes_for_dedup_keys(&["dk1"]).unwrap();
    let stored = r#"cleanup:archive:v1:["search:poster"]"#;
    assert_eq!(notes["dk1"].as_deref(), Some(stored));
    drop(ro);

    // Second search-and-archive run skips dk1 even if user later unarchived it.
    let arch_again =
        search_and_archive_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
            .unwrap();
    assert_eq!(arch_again.matched, 0);
    assert_eq!(arch_again.archived, 0);

    // Simulate user manually archiving dk-manual and a foreign item not in state.sqlite3.
    backend
        .archive_keys
        .lock()
        .unwrap()
        .extend(["dk-manual".to_owned(), "dk-foreign".to_owned()]);

    let to_trash_dry = archive_to_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        true,
        None,
        false,
    )
    .unwrap();
    assert_eq!(to_trash_dry.archived_remote, 3);
    assert_archive_trash_counts(&to_trash_dry, 2, 0, 0);
    assert_eq!(to_trash_dry.not_completed, None);
    assert!(!to_trash_dry.has_failures());
    assert!(backend.trashed.lock().unwrap().is_empty());

    let to_trash_live = archive_to_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(to_trash_live.archived_remote, 3);
    assert_eq!(to_trash_live.matched_uploaded, 2);
    assert_eq!(to_trash_live.trashed, 2);
    assert!(!to_trash_live.has_failures());
    assert_eq!(
        *backend.trashed.lock().unwrap(),
        vec!["dk-manual".to_owned(), "dk1".to_owned()]
    );

    let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.trashed_dedup_keys_with_note("search:poster").unwrap(),
        vec!["dk1".to_owned()]
    );
    assert_eq!(
        ro.trashed_dedup_keys_with_note(MANUAL_ARCHIVE_TRASH_NOTE)
            .unwrap(),
        vec!["dk-manual".to_owned()]
    );
    drop(ro);

    // Both keyword-specific restore and "archive" manual restore work from bin.
    *backend.bin_keys.lock().unwrap() = vec!["dk1".to_owned(), "dk-manual".to_owned()];
    let restored_kw = restore_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        "poster",
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(restored_kw, 1);
    let restored_manual = restore_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        MANUAL_ARCHIVE_TRASH_NOTE,
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(restored_manual, 1);
}

#[test]
fn archive_to_trash_stop_and_failure_reporting() {
    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let db_path = db.db_path.clone();

    let mut p1 = PhotoRecord::new("pid1", "post1", PhotoStatus::Uploaded);
    p1.dedup_key = Some("dk-arch".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post1".to_owned()],
            &[p1],
            Some("Alb"),
            &[PostRecord::new("post1")],
        )
        .unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend {
        archive_keys: Mutex::new(vec!["dk-arch".to_owned()]),
        ..MockFeMaintenanceBackend::default()
    });
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    // Stopping before the first page is not a completed empty scan or a failed batch.
    let db_before = w2g_db::db_version_token(&db_path);
    let stopped = StopEvent::new();
    stopped.set();
    let stop_sum = archive_to_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        false,
        Some(&stopped),
        false,
    )
    .unwrap();
    assert!(stop_sum.scan_stopped && stop_sum.has_failures());
    assert_eq!(stop_sum.archived_remote, 0);
    assert_archive_trash_counts(&stop_sum, 0, 0, 0);
    assert_eq!(stop_sum.not_completed, None, "no Archive plan was made");
    assert_eq!(backend.archive_calls.load(Ordering::Relaxed), 0);
    assert_eq!(backend.trash_calls.load(Ordering::Relaxed), 0);
    assert_eq!(w2g_db::db_version_token(&db_path), db_before);
    let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    assert!(ro.has_uploaded_dedup_key("dk-arch").unwrap());

    // Failed remote trash batch sets `failed > 0` and leaves rows `uploaded`.
    *backend.fail_trash_calls.lock().unwrap() = true;
    let fail_sum = archive_to_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(fail_sum.trashed, 0);
    assert_eq!(fail_sum.failed, 1);
    assert!(!fail_sum.scan_stopped && fail_sum.has_failures());
    assert!(backend.trash_calls.load(Ordering::Relaxed) > 0);
    assert!(backend.trashed.lock().unwrap().is_empty());
    assert!(ro.has_uploaded_dedup_key("dk-arch").unwrap());
}

#[test]
fn collection_notes_and_multi_source_restore_walk_bin_once() {
    use w2g_sync::maint::search_trash::{
        format_collection_archive_note, format_collection_trash_note,
        restore_trash_sources_pass_with_sleep,
    };

    assert_eq!(
        format_collection_trash_note("Identity"),
        "collection:Identity"
    );
    assert_eq!(
        format_collection_archive_note("Identity"),
        "archive:collection:Identity"
    );

    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let db_path = db.db_path.clone();

    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post1".to_owned(), "post2".to_owned(), "post3".to_owned()],
            &[
                make_uploaded_dedup_photo("pid1", "post1", "dk-old-col"),
                make_uploaded_dedup_photo("pid2", "post2", "dk-new-col"),
                make_uploaded_dedup_photo("pid3", "post3", "dk-arch-col"),
            ],
            Some("Alb"),
            &[
                PostRecord::new("post1"),
                PostRecord::new("post2"),
                PostRecord::new("post3"),
            ],
        )
        .unwrap();
    db.photos
        .mark_trashed_by_dedup_keys(&HashMap::from([
            ("dk-old-col".to_owned(), format_trash_note("Identity")),
            (
                "dk-new-col".to_owned(),
                format_collection_trash_note("Books & magazines"),
            ),
        ]))
        .unwrap();
    db.photos
        .mark_archived_notes_by_dedup_keys(&HashMap::from([(
            "dk-arch-col".to_owned(),
            format_collection_archive_note("Social"),
        )]))
        .unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend {
        bin_keys: Mutex::new(vec![
            "dk-old-col".to_owned(),
            "dk-new-col".to_owned(),
            "dk-arch-col".to_owned(),
        ]),
        archive_keys: Mutex::new(vec!["dk-arch-col".to_owned()]),
        ..MockFeMaintenanceBackend::default()
    });
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    // A legacy Archive note could represent either a literal keyword or a Collection.
    let arch_trashed = archive_to_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(arch_trashed.trashed, 1);
    assert_eq!(
        restore_test_source(&settings, &gp, "collection:Social", false).unwrap(),
        0
    );
    assert_eq!(
        restore_test_source(&settings, &gp, "archive", false).unwrap(),
        0
    );

    // Multi-source restore recovers both legacy `search:Identity` and `collection:Books & magazines`.
    let dry_count = restore_trash_sources_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        &["Identity".to_owned(), "Books & magazines".to_owned()],
        true,
        None,
        false,
    )
    .unwrap();
    assert_eq!(dry_count, 2);

    let restored = restore_trash_sources_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        &["Identity".to_owned(), "Books & magazines".to_owned()],
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(restored, 2);
    let mut restored_keys = backend.restored.lock().unwrap().clone();
    restored_keys.sort();
    assert_eq!(
        restored_keys,
        vec!["dk-new-col".to_owned(), "dk-old-col".to_owned()]
    );
    let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    assert!(ro.has_uploaded_dedup_key("dk-old-col").unwrap());
    assert!(ro.has_uploaded_dedup_key("dk-new-col").unwrap());
    assert!(!ro.has_uploaded_dedup_key("dk-arch-col").unwrap());
}
