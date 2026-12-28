fn seed_restore_provenance_fixture(db: &SyncDatabase) {
    let mut alias = make_uploaded_dedup_photo("same_key", "alias", "dk1");
    alias.status = PhotoStatus::Trashed;
    alias.last_error = Some("manual".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["target", "alias", "legacy", "missing", "single"],
            &[
                make_uploaded_dedup_photo("target", "target", "dk1"),
                alias,
                make_uploaded_dedup_photo("legacy", "legacy", "dk-legacy"),
                make_uploaded_dedup_photo("missing", "missing", "dk-missing"),
                make_uploaded_dedup_photo("single", "single", "dk-single"),
            ],
            Some("Alb"),
            &["target", "alias", "legacy", "missing", "single"].map(PostRecord::new),
        )
        .unwrap();
    db.photos
        .mark_trashed_by_dedup_keys(&HashMap::from([
            (
                "dk-legacy".to_owned(),
                "search:poster, collection:Distraction".to_owned(),
            ),
            (
                "dk-missing".to_owned(),
                "collection:Screenshots & recordings".to_owned(),
            ),
            (
                "dk-single".to_owned(),
                "search:confident, older label".to_owned(),
            ),
        ]))
        .unwrap();
}

fn check_combined_restore(archive_first: bool) {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    seed_restore_provenance_fixture(&db);
    let literal_keyword = format!("{}, collection:Distraction", "genuine label ".repeat(40));
    let collection = "Screenshots & recordings";
    settings.search_trash.keywords = [(literal_keyword.clone(), KeywordScope::All)].into();
    settings.search_trash.collections = vec![collection.to_owned()];
    let backend = Arc::new(MockFeMaintenanceBackend {
        bin_keys: Mutex::new(vec![
            "dk1".to_owned(),
            "dk-legacy".to_owned(),
            "dk-single".to_owned(),
        ]),
        proto_search_dk: Mutex::new(Some("dk1".to_owned())),
        ..MockFeMaintenanceBackend::default()
    });
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    let selected = if archive_first {
        let sum = search_and_archive_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&gp),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(sum.archived, 1);
        let sum = archive_to_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db.db_path,
            Some(&gp),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(sum.trashed, 1);
        format!("search:{literal_keyword}")
    } else {
        let sum =
            search_and_trash_pass_with_sleep(&settings, &db.db_path, Some(&gp), false, None, false)
                .unwrap();
        assert_eq!(sum.trashed, 1);
        format!("collection:{collection}")
    };

    assert_eq!(
        restore_test_source(&settings, &gp, "collection:Distraction", false).unwrap(),
        0
    );
    assert_eq!(
        restore_test_source(&settings, &gp, "search:poster", false).unwrap(),
        0
    );
    assert_eq!(
        restore_test_source(
            &settings,
            &gp,
            "search:poster, collection:Distraction",
            false
        )
        .unwrap(),
        0
    );
    assert!(backend.restored.lock().unwrap().is_empty());
    assert!(restore_test_source(&settings, &gp, &selected, true).unwrap() >= 1);

    *backend.fail_restore_on_call.lock().unwrap() = Some(1);
    assert!(restore_test_source(&settings, &gp, &selected, false).is_err());
    assert!(!db.read_view().has_uploaded_dedup_key("dk1").unwrap());
    *backend.fail_restore_on_call.lock().unwrap() = None;
    assert_eq!(
        restore_test_source(&settings, &gp, &selected, false).unwrap(),
        2
    );
    assert_eq!(*backend.restored.lock().unwrap(), vec!["dk1".to_owned()]);
    assert!(db.read_view().has_uploaded_dedup_key("dk1").unwrap());
    assert!(!db.read_view().has_uploaded_dedup_key("dk-legacy").unwrap());
    assert!(!db.read_view().has_uploaded_dedup_key("dk-missing").unwrap());
    assert_eq!(
        restore_test_source(&settings, &gp, "confident, older label", false).unwrap(),
        1
    );
}

#[test]
fn search_trash_restores_shared_key_by_exact_collection_source() {
    check_combined_restore(false);
}

#[test]
fn archive_sweep_preserves_exact_keyword_including_punctuation_and_long_labels() {
    check_combined_restore(true);
}

#[test]
fn restore_dedup_and_archive_keyword_precedence() {
    use w2g_sync::maint::search_trash::{
        format_collection_trash_note, format_trash_note, restore_trash_sources_pass_with_sleep,
    };

    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let db_path = db.db_path.clone();

    db.photos
        .record_batch_sync(
            "u1",
            1,
            &[
                "p2".to_owned(),
                "p3".to_owned(),
                "p4".to_owned(),
                "p5".to_owned(),
            ],
            &[
                make_uploaded_dedup_photo("pid2", "p2", "dk-arch-kw"),
                make_uploaded_dedup_photo("pid3", "p3", "dk-arch-manual"),
                make_uploaded_dedup_photo("pid4a", "p4", "dk-shared"),
                make_uploaded_dedup_photo("pid4b", "p5", "dk-shared"),
            ],
            Some("Alb"),
            &[
                PostRecord::new("p2"),
                PostRecord::new("p3"),
                PostRecord::new("p4"),
                PostRecord::new("p5"),
            ],
        )
        .unwrap();
    db.photos
        .mark_trashed_by_dedup_keys(&HashMap::from([
            ("dk-arch-kw".to_owned(), format_trash_note("archive")),
            ("dk-arch-manual".to_owned(), "archive".to_owned()),
            ("dk-shared".to_owned(), "search:Identity".to_owned()),
        ]))
        .unwrap();
    // Mark again under collection note to simulate mixed legacy/new notes on dk-shared rows.
    db.photos
        .mark_trashed_by_dedup_keys(&HashMap::from([(
            "dk-shared".to_owned(),
            format_collection_trash_note("Identity"),
        )]))
        .unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend {
        bin_keys: Mutex::new(vec![
            "dk-arch-kw".to_owned(),
            "dk-arch-manual".to_owned(),
            "dk-shared".to_owned(),
        ]),
        ..MockFeMaintenanceBackend::default()
    });
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    // `--keyword archive` must NOT restore manual `"archive"` rows when `search:archive` exists.
    assert_eq!(
        restore_trash_sources_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            &["archive".to_owned()],
            false,
            None,
            false,
        )
        .unwrap(),
        1
    );
    let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    assert!(ro.has_uploaded_dedup_key("dk-arch-kw").unwrap());
    assert_eq!(
        ro.trashed_dedup_keys_with_note("archive").unwrap(),
        vec!["dk-arch-manual".to_owned()]
    );
    drop(ro);

    // Duplicate --keyword values and shared dedup_key across rows restore once remotely.
    backend.restored.lock().unwrap().clear();
    assert_eq!(
        restore_trash_sources_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            &["Identity".to_owned(), "Identity".to_owned()],
            true,
            None,
            false,
        )
        .unwrap(),
        1
    );
    restore_trash_sources_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        &[
            "collection:Identity".to_owned(),
            "search:Identity".to_owned(),
        ],
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(
        *backend.restored.lock().unwrap(),
        vec!["dk-shared".to_owned()]
    );
}
