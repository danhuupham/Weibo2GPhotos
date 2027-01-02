#[test]
fn search_trash_respects_album_include_exclude_and_prunes_empty_scopes() {
    use w2g_sync::maint::search_trash::SearchSourceStatus;
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.app_home = dir.path().to_path_buf();
    let db_path = db.db_path.clone();

    for (uid, alb, dk) in [
        ("u1", "AlbA", "dk-a"),
        ("u2", "AlbB", "dk-b"),
        ("u3", "AlbC", "dk-c"),
    ] {
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["p1".to_owned()],
                &[make_uploaded_dedup_photo(&format!("pid-{uid}"), "p1", dk)],
                Some(alb),
                &[PostRecord::new("p1")],
            )
            .unwrap();
    }
    drop(db);

    let backend = Arc::new(MultiItemSearchBackend {
        search_calls: AtomicUsize::new(0),
        keyword_fixture: KeywordFixture::Normal,
        trashed: Mutex::new(Vec::new()),
        archived: Mutex::new(Vec::new()),
        stop_on_fixture_event: Mutex::default(),
    });
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MultiItemSearchBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    // 1. Disjoint shared and keyword include lists make zero RPC calls.
    settings.search_trash.include_albums = Some(vec!["AlbA".to_owned()]);
    settings.search_trash.keywords = [(
        "couple".to_owned(),
        KeywordScope::Filtered {
            only: Some(vec!["AlbC".to_owned()]),
            except: vec![],
        },
    )]
    .into();
    let pruned =
        search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
            .unwrap();
    assert_eq!(pruned.sources_checked, 0);
    assert_eq!(pruned.matched, 0);
    assert_eq!(pruned.source_results.len(), 1);
    assert_eq!(pruned.source_results[0].label, "couple");
    assert_eq!(
        pruned.source_results[0].status,
        SearchSourceStatus::SkippedScope
    );
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);

    // 2. Pass-wide `include_albums = ["AlbA", "AlbB"]` + `exclude_albums = ["AlbB"]` applies to both keywords and collections.
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
    settings.search_trash.include_albums = Some(vec!["AlbA".to_owned(), "AlbB".to_owned()]);
    settings.search_trash.exclude_albums = vec!["AlbB".to_owned()];
    let sum = search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
        .unwrap();
    assert_eq!(sum.sources_checked, 2);
    assert_eq!(sum.matched, 1);
    assert_eq!(sum.trashed, 1);
    // `dk-b` (excluded) and `dk-c` (not in include_albums) are counted per source; `dk-foreign` is ignored.
    assert_eq!(sum.skipped_excluded, 4);
    assert_eq!(sum.unique_skipped, Some(3));
    // Each source independently found the same four unique keys; only one
    // tracked key survived scope filters. Both rows can report its completed
    // mutation, but the global target/RPC count must still be exactly one.
    assert_eq!(sum.source_results.len(), 2);
    for (source, label) in sum
        .source_results
        .iter()
        .zip(["poster", "Screenshots & recordings"])
    {
        assert_eq!(source.label, label);
        assert_eq!(source.status, SearchSourceStatus::Planned);
        assert_eq!(
            (
                source.found,
                source.uploaded,
                source.excluded,
                source.eligible
            ),
            (4, 3, 2, 1)
        );
        assert_eq!(
            (source.applied, source.failed, source.not_completed),
            (1, 0, 0)
        );
    }
    assert_eq!(*backend.trashed.lock().unwrap(), vec!["dk-a".to_owned()]);
}

#[test]
fn search_archive_still_distinguishes_local_state_from_missing_keys() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
    let photos = [
        ("active", PhotoStatus::Uploaded, Some("dk-a")),
        ("old-copy", PhotoStatus::Trashed, Some("dk-a")),
        ("removed", PhotoStatus::Trashed, Some("dk-b")),
        ("alias", PhotoStatus::Duplicate, Some("dk-b")),
        ("unfinished", PhotoStatus::Pending, Some("dk-c")),
        ("no-key", PhotoStatus::Uploaded, None),
    ]
    .map(|(pid, status, key)| {
        let mut photo = PhotoRecord::new(pid, "post", status);
        photo.dedup_key = key.map(str::to_owned);
        photo
    });
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post"],
            &photos,
            Some("Fixture Album"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    let (backend, client) = budget_fixture_backend();
    let run = |preview| {
        search_and_archive_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            preview,
            None,
            false,
        )
        .unwrap()
    };
    let before = w2g_db::db_version_token(&db.db_path);
    let preview = run(true);
    assert_eq!(w2g_db::db_version_token(&db.db_path), before);
    assert!(backend.trashed.lock().unwrap().is_empty());
    let (applied, log) =
        crate::support::capture_fixture_log(dir.path(), "search_skip_reasons", || run(false));
    let events: Vec<_> = log
        .lines()
        .filter(|line| line.contains("regression=search_skip_reasons"))
        .filter(|line| {
            line.contains("event=search_key_skips") || line.contains("event=search_source_outcome")
        })
        .collect();
    assert_eq!(events.len(), 3, "one distinct-key total and two sources");
    assert!(events[0].contains("event=search_key_skips"));
    for line in events {
        assert!(line.contains("skipped_untracked=1"));
        assert!(line.contains("skipped_local_trashed=1"));
        assert!(line.contains("skipped_other_status=1"));
        assert!(!line.contains("not_uploaded") && !line.contains("not uploaded"));
        assert!(
            !line.contains("dk-"),
            "skip diagnostics must not expose keys"
        );
    }
    let repeated = run(false);
    for (result, active) in [(&preview, 1), (&applied, 1), (&repeated, 0)] {
        assert_eq!(result.matched, active);
        assert_eq!(result.unique_skipped, Some(4 - active));
        assert_eq!(result.source_results.len(), 2);
        for source in &result.source_results {
            assert_eq!(
                (source.found, source.uploaded, source.eligible),
                (4, 1, active)
            );
            assert_eq!(source.already_archived, 1 - active);
            let fields = serde_json::to_value(source).unwrap();
            assert_eq!(fields["skipped_local_trashed"], 1);
            assert_eq!(fields["skipped_other_status"], 1);
            assert_eq!(fields["skipped_untracked"], 1);
        }
    }
    assert_eq!(
        (preview.archived, applied.archived, repeated.archived),
        (0, 1, 0)
    );
    assert_eq!(*backend.archived.lock().unwrap(), ["dk-a"]);
}

#[test]
fn search_trash_uses_remote_results_once_per_pass_and_keeps_local_history() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.search_trash.keywords = [("poster".into(), KeywordScope::All)].into();
    settings.search_trash.collections = vec!["Screenshots & recordings".into()];
    let mut old = PhotoRecord::new("old", "post", PhotoStatus::Trashed);
    old.dedup_key = Some("dk-b".into());
    old.last_error = Some("search:previous".into());
    let mut duplicate = PhotoRecord::new("copy", "post", PhotoStatus::Duplicate);
    duplicate.dedup_key = Some("dk-c".into());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post"],
            &[
                make_uploaded_dedup_photo("new", "post", "dk-a"),
                old,
                duplicate,
            ],
            Some("Allowed"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    let (backend, client) = budget_fixture_backend();
    let preview = |s: &Settings| {
        search_and_trash_pass_with_sleep(s, &db.db_path, Some(&client), true, None, false).unwrap()
    };
    let before = w2g_db::db_version_token(&db.db_path);
    let plan = preview(&settings);
    assert_eq!(
        (plan.matched, plan.trashed, plan.unique_skipped),
        (4, 0, Some(0))
    );
    assert!(
        plan.source_results
            .iter()
            .all(|s| s.uploaded == 1 && s.eligible == 4 && s.skipped_untracked == 0)
    );
    let archive = search_and_archive_pass_with_sleep(
        &settings,
        &db.db_path,
        Some(&client),
        true,
        None,
        false,
    )
    .unwrap();
    assert_eq!(archive.matched, 1);
    assert_eq!(w2g_db::db_version_token(&db.db_path), before);
    assert!(backend.trashed.lock().unwrap().is_empty());

    // A filtered source must prove ownership. Untracked results cannot satisfy even an exclusion-only rule.
    settings.search_trash.exclude_albums = vec!["Protected".into()];
    let filtered = preview(&settings);
    assert_eq!((filtered.matched, filtered.unique_skipped), (3, Some(1)));
    settings.search_trash.exclude_albums = vec!["Allowed".into()];
    assert_eq!(preview(&settings).matched, 0);
    settings.search_trash.exclude_albums.clear();

    let (result, log) = crate::support::capture_fixture_log(dir.path(), "remote_trash", || {
        search_and_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), false, None, false)
            .unwrap()
    });
    let counts = log
        .lines()
        .find(|line| {
            line.contains("regression=remote_trash") && line.contains("event=search_key_matches")
        })
        .unwrap();
    assert!(
        counts.contains("untracked=1")
            && counts.contains("local_trashed=1")
            && counts.contains("other_status=1")
    );
    assert!(!counts.contains("dk-"));
    assert_eq!((result.matched, result.trashed), (4, 4));
    let keys = ["dk-a", "dk-b", "dk-c", "dk-foreign"];
    assert_eq!(*backend.trashed.lock().unwrap(), keys);
    assert_eq!(
        db.photos
            .trashed_dedup_keys_with_note("search:previous")
            .unwrap(),
        ["dk-b"]
    );
    assert_eq!(
        db.query_photo_detail("u1", "copy")
            .unwrap()
            .unwrap()
            .item
            .status,
        "duplicate"
    );
    let local = db.read_view().cleanup_key_matches(&keys).unwrap();
    assert_eq!(
        (
            local.local_trashed.len(),
            local.other_status.len(),
            local.untracked
        ),
        (2, 1, 1)
    );

    // The same remote results on a new scheduled pass must be sent again.
    settings.search_trash.scheduled_search_allow_all_albums = true;
    backend.trashed.lock().unwrap().clear();
    let repeated =
        auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), None, false).unwrap();
    assert_eq!(repeated.search.trashed, 4);
    assert_eq!(*backend.trashed.lock().unwrap(), keys);
}

fn seed_shared_search_keys(db: &SyncDatabase) {
    for (uid, pid, album, key, media_key) in [
        ("u1", "only-a", "AlbA", Some("dk-a"), "mk-a"),
        ("u1", "shared-a", "AlbA", Some("dk-b"), "mk-b"),
        ("u2", "shared-b", "AlbB", Some("dk-b"), "mk-b"),
        ("u1", "alias-a", "AlbA", Some("dk-c"), "mk-c"),
        ("u2", "alias-b", "AlbB", None, "mk-c"),
    ] {
        let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
        photo.media_key = Some(media_key.to_owned());
        photo.dedup_key = key.map(str::to_owned);
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[pid],
                &[photo],
                Some(album),
                &[PostRecord::new(pid)],
            )
            .unwrap();
    }
}

#[test]
fn manual_scoped_search_actions_skip_shared_items_and_media_key_aliases() {
    for archive in [false, true] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
        if archive {
            settings.search_trash.exclude_albums = vec!["AlbB".to_owned()];
        } else {
            settings.search_trash.include_albums = Some(vec!["AlbA".to_owned()]);
        }
        seed_shared_search_keys(&db);
        let backend = Arc::new(MultiItemSearchBackend {
            search_calls: AtomicUsize::new(0),
            keyword_fixture: KeywordFixture::Normal,
            trashed: Mutex::new(Vec::new()),
            archived: Mutex::new(Vec::new()),
            stop_on_fixture_event: Mutex::default(),
        });
        let gp = GPhotosClient::with_backend(
            "auth=mock",
            Arc::<MultiItemSearchBackend>::clone(&backend),
        );
        if archive {
            let preview = search_and_archive_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&gp),
                true,
                None,
                false,
            )
            .unwrap();
            let applied = search_and_archive_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&gp),
                false,
                None,
                false,
            )
            .unwrap();
            assert_eq!((preview.matched, preview.archived), (1, 0));
            assert_eq!(
                (applied.matched, applied.archived, applied.skipped_excluded),
                (1, 1, 4)
            );
            assert_eq!(*backend.archived.lock().unwrap(), ["dk-a"]);
        } else {
            let preview = search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&gp),
                true,
                None,
                false,
            )
            .unwrap();
            let applied = search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&gp),
                false,
                None,
                false,
            )
            .unwrap();
            assert_eq!((preview.matched, preview.trashed), (1, 0));
            assert_eq!(
                (applied.matched, applied.trashed, applied.skipped_excluded),
                (1, 1, 4)
            );
            assert_eq!(*backend.trashed.lock().unwrap(), ["dk-a"]);
        }
        for (uid, pid) in [
            ("u1", "shared-a"),
            ("u2", "shared-b"),
            ("u1", "alias-a"),
            ("u2", "alias-b"),
        ] {
            let row = db.query_photo_detail(uid, pid).unwrap().unwrap().item;
            assert_eq!(row.status, "uploaded");
            assert_eq!(row.last_error, None);
        }
    }
}
