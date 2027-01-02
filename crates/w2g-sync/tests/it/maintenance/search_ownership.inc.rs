#[test]
fn search_trash_respects_album_include_exclude_and_prunes_empty_scopes() {
    use w2g_core::config::apply_search_trash_cli_albums;
    use w2g_sync::maint::search_trash::SearchSourceStatus;
    let dir = TempDir::new().unwrap();
    let albums = [("AlbA", "u1"), ("AlbB", "u2"), ("AlbC", "u3")]
        .map(|(a, u)| (a.into(), vec![u.into()]))
        .to_vec();
    let (mut settings, db) = temp_settings_and_db(dir.path(), albums);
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

    // Explicitly selecting no owners leaves this source inactive without spending search quota.
    settings.search_trash.include_albums = Some(vec!["AlbA".to_owned()]);
    settings.search_trash.keywords = [(
        "couple".to_owned(),
        KeywordScope::Filtered {
            only: Some(vec![]),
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

    // A keyword cannot match a strict CLI scope disjoint from its explicit inclusion.
    settings.search_trash.keywords["couple"] = keyword_scope(Some(&["AlbC"]), &[]);
    apply_search_trash_cli_albums(&mut settings, &["AlbA".into()], &[]).unwrap();
    let disjoint =
        search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
            .unwrap();
    assert_eq!(disjoint.sources_checked, 0);
    assert_eq!(
        disjoint.source_results[0].status,
        SearchSourceStatus::SkippedScope
    );
    assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);
    assert!(backend.trashed.lock().unwrap().is_empty());

    // An explicit CLI scope narrows both collections and keywords on this invocation only.
    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
    settings.search_trash.exclude_albums = vec!["AlbA".into()]; // Retired for Trash only.
    apply_search_trash_cli_albums(&mut settings, &["AlbA,AlbB".into()], &["AlbB".into()]).unwrap();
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
    let mut pending = PhotoRecord::new("pending-copy", "post", PhotoStatus::Pending);
    pending.dedup_key = Some("dk-c".into());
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
                pending,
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

    // Retired persistent filters cannot narrow either a collection or an unfiltered keyword.
    settings.search_trash.include_albums = Some(vec![]);
    settings.search_trash.exclude_albums = vec!["Allowed".into()];
    let legacy = preview(&settings);
    assert_eq!(legacy.matched, 4);
    assert!(
        legacy
            .source_results
            .iter()
            .all(|source| source.eligible == 4)
    );

    // Filters on the keyword must not remove the same remote key from an unrestricted collection.
    settings.search_trash.keywords["poster"] = keyword_scope(None, &["Allowed"]);
    let overlap = preview(&settings);
    assert_eq!(overlap.source_results[0].eligible, 1); // Unknown remote key only.
    assert_eq!(overlap.source_results[1].eligible, 4);
    assert_eq!(overlap.matched, 4);
    settings.search_trash.keywords["poster"] = KeywordScope::All;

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
    assert_eq!(
        db.query_photo_detail("u1", "pending-copy")
            .unwrap()
            .unwrap()
            .item
            .status,
        "pending"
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

    // Repeated remote matches (including an explicitly restored tracked row) remain authoritative.
    db.photos
        .restore_trashed_by_dedup_keys_any_note(&["dk-a"])
        .unwrap();
    assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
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
fn explicit_cli_trash_scope_and_search_archive_skip_shared_items_and_media_key_aliases() {
    for archive in [false, true] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
        if archive {
            settings.search_trash.exclude_albums = vec!["AlbB".to_owned()];
        } else {
            settings.search_trash_cli_albums = Some((Some(vec!["AlbA".to_owned()]), vec![]));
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

#[test]
fn keyword_owners_handle_shared_keys_aliases_and_unknown_results() {
    for (scope, expected) in [
        // Only B owns the alias without a dedup key; both B matches qualify on include.
        (
            keyword_scope(Some(&["AlbB"]), &["AlbB"]),
            vec!["dk-b", "dk-c"],
        ),
        // B protects both kinds of shared key, but not an unknown item.
        (keyword_scope(None, &["AlbB"]), vec!["dk-a", "dk-foreign"]),
        (keyword_scope(Some(&["No matching album"]), &[]), vec![]),
    ] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        seed_shared_search_keys(&db);
        settings.search_trash.keywords = [("poster".into(), scope)].into();
        let (backend, client) = budget_fixture_backend();
        let version = w2g_db::db_version_token(&db.db_path);
        let run = |preview| {
            search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                preview,
                None,
                false,
            )
            .unwrap()
        };
        let preview = run(true);
        assert_eq!(preview.matched, expected.len());
        assert_eq!(preview.trashed, 0);
        assert_eq!(w2g_db::db_version_token(&db.db_path), version);
        assert!(backend.trashed.lock().unwrap().is_empty());

        let applied = run(false);
        assert_eq!(applied.matched, preview.matched);
        assert_eq!(applied.trashed, expected.len());
        assert_eq!(*backend.trashed.lock().unwrap(), expected);

        if expected.contains(&"dk-c") {
            for (uid, pid) in [("u1", "alias-a"), ("u2", "alias-b")] {
                let row = db.query_photo_detail(uid, pid).unwrap().unwrap();
                assert_eq!(row.item.status, "trashed");
                assert_eq!(row.dedup_key.as_deref(), Some("dk-c"));
                assert_eq!(row.item.last_error.as_deref(), Some("search:poster"));
            }
            let bin = scripted_restore_backend(
                [(None, json!([[["id-c", null, null, "dk-c"]], null]))].into(),
            );
            assert_eq!(
                restore_test_source(&settings, &mock_gp_client(&bin), "search:poster", false)
                    .unwrap(),
                2
            );
            assert_eq!(*bin.restored.lock().unwrap(), ["dk-c"]);
            for (uid, pid) in [("u1", "alias-a"), ("u2", "alias-b")] {
                let row = db.query_photo_detail(uid, pid).unwrap().unwrap().item;
                assert_eq!(row.status, "uploaded");
                assert_eq!(row.last_error, None);
            }
        } else {
            let row = db.query_photo_detail("u2", "alias-b").unwrap().unwrap();
            assert_eq!(row.item.status, "uploaded");
            assert_eq!(row.dedup_key, None);
        }
    }
}

#[test]
fn ambiguous_media_owners_can_protect_but_never_authorize_keyword_trash() {
    for (scope, expected) in [
        (keyword_scope(Some(&["B"]), &[]), vec!["dk-b"]),
        (keyword_scope(Some(&["C"]), &[]), vec![]),
        (keyword_scope(None, &["C"]), vec!["dk-foreign"]),
    ] {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        for (uid, album, pid, key, media) in [
            ("ua", "A", "a", Some("dk-a"), "shared"),
            ("ub", "B", "b", Some("dk-b"), "shared"),
            ("uc", "C", "c", None, "shared"),
            ("ua", "A", "d", Some("dk-c"), "one-of-two"),
            ("ua", "A", "e", Some("dk-c"), "other-of-two"),
            ("uc", "C", "f", None, "one-of-two"),
        ] {
            let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
            photo.dedup_key = key.map(str::to_owned);
            photo.media_key = Some(media.to_owned());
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
        settings.search_trash.keywords = [("poster".into(), scope)].into();
        let (backend, client) = budget_fixture_backend();
        let run = |preview| {
            search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                preview,
                None,
                false,
            )
            .unwrap()
        };
        assert_eq!(run(true).matched, expected.len());
        assert!(backend.trashed.lock().unwrap().is_empty());
        assert_eq!(run(false).trashed, expected.len());
        assert_eq!(*backend.trashed.lock().unwrap(), expected);
    }
}
