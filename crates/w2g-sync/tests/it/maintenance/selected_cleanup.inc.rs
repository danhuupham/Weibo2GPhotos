fn seed_photo_actions_db(db_path: &Path) {
    use w2g_db::SyncDatabase;

    let db = SyncDatabase::open(db_path).unwrap();
    let mut p1 = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Uploaded);
    p1.dedup_key = Some("dk_1".to_owned());
    p1.media_key = Some("mk_1".to_owned());
    let mut p2 = PhotoRecord::new("pid_2", "post_1", PhotoStatus::Uploaded);
    p2.dedup_key = Some("dk_2".to_owned());
    let mut p_amb_u1 = PhotoRecord::new("pid_amb", "post_2", PhotoStatus::Uploaded);
    p_amb_u1.dedup_key = Some("dk_amb_1".to_owned());
    let p_no_dk = PhotoRecord::new("pid_no_dk", "post_2", PhotoStatus::Uploaded);
    let p_noface = PhotoRecord::new("pid_noface", "post_2", PhotoStatus::NoFace);
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1", "post_2"],
            &[p1, p2, p_amb_u1, p_no_dk, p_noface],
            Some("Alb1"),
            &[PostRecord::new("post_1"), PostRecord::new("post_2")],
        )
        .unwrap();
    let _pick = db.albums.set_cover_pick("u1", "pid_1").unwrap();

    let mut p_amb_u2 = PhotoRecord::new("pid_amb", "post_3", PhotoStatus::Uploaded);
    p_amb_u2.dedup_key = Some("dk_amb_2".to_owned());
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post_3"],
            &[p_amb_u2],
            Some("Alb2"),
            &[PostRecord::new("post_3")],
        )
        .unwrap();
}

fn cleanup_fixture(
    db: &SyncDatabase,
    uid: &str,
    pid: &str,
    album: &str,
    key: Option<&str>,
    media_key: &str,
) -> (String, String) {
    let entry = w2g_core::config_profiles::AlbumEntry::new(album, vec![uid.to_owned()]);
    db.albums.upsert_album_entry(None, entry).unwrap();
    db.albums
        .set_album_id(album, &format!("id-{album}"))
        .unwrap();
    let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
    photo.taken_ts = Some(1_700_000_000.0); // 2023, well away from a year boundary.
    photo.dedup_key = key.map(str::to_owned);
    photo.media_key = Some(media_key.to_owned());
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
    (uid.to_owned(), pid.to_owned())
}

#[test]
fn selected_cleanup_blocks_other_owners_and_deduplicates_reviewed_keys() {
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, PhotoActionOutcome, apply_photo_cleanup_preview, preview_photo_cleanup,
    };

    for kind in [PhotoActionKind::Archive, PhotoActionKind::Trash] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("preview.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let a = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
        let b = cleanup_fixture(&db, "200", "photo-b", "Album B", Some("dk"), "mk");
        let preview = preview_photo_cleanup(&path, kind, vec![a.clone()]).unwrap();
        assert_eq!(preview.actionable_count(), 0);
        assert_eq!(preview.items()[0].outcome, PhotoActionOutcome::Skipped);
        assert!(
            preview.items()[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("Album B")
        );

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
        assert!(apply_photo_cleanup_preview(&path, "", Some(&gp), preview, None, false).is_err());
        assert_eq!(
            *backend.trashed.lock().unwrap(),
            Vec::<String>::new(),
            "unexpected Google Photos Trash RPCs"
        );
        assert_eq!(
            *backend.archived.lock().unwrap(),
            Vec::<(Vec<String>, bool)>::new(),
            "unexpected Google Photos Archive RPCs"
        );

        let joint = preview_photo_cleanup(&path, kind, vec![a.clone(), b.clone()]).unwrap();
        assert_eq!(joint.items().len(), 2);
        assert_eq!(joint.actionable_count(), 1);
        let result = apply_photo_cleanup_preview(&path, "", Some(&gp), joint, None, false).unwrap();
        assert_eq!(result.applied, 2);
        match kind {
            PhotoActionKind::Archive => {
                assert_eq!(
                    backend.archived.lock().unwrap().as_slice(),
                    &[(vec!["dk".to_owned()], true)]
                );
                assert_eq!(
                    *backend.trashed.lock().unwrap(),
                    Vec::<String>::new(),
                    "unexpected Google Photos Trash RPCs"
                );
            }
            PhotoActionKind::Trash => {
                assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk"]);
                assert_eq!(
                    *backend.archived.lock().unwrap(),
                    Vec::<(Vec<String>, bool)>::new(),
                    "unexpected Google Photos Archive RPCs"
                );
            }
            other => panic!("unexpected action {other:?}"),
        }
        for (uid, pid) in [a, b] {
            let item = w2g_db::ReadOnlyDb::open(&path)
                .unwrap()
                .query_photo_detail(&uid, &pid)
                .unwrap()
                .unwrap()
                .item;
            if kind == PhotoActionKind::Archive {
                assert_eq!(item.status, "uploaded");
                assert!(
                    item.last_error
                        .as_deref()
                        .unwrap()
                        .contains("manual-archive")
                );
            } else {
                assert_eq!(item.status, "trashed");
            }
        }
    }
}

#[test]
fn reviewed_legacy_recovery_needs_only_one_unambiguous_library_identity() {
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
    };

    for (kind, status) in [
        (PhotoActionKind::Unarchive, "uploaded"),
        (PhotoActionKind::Restore, "trashed"),
    ] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("recovery.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let a = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
        let b = cleanup_fixture(&db, "200", "photo-b", "Album B", Some("dk"), "mk");
        db.albums.set_album_id("Album B", "").unwrap();
        let fixture = rusqlite::Connection::open(&path).unwrap();
        fixture
            .execute("UPDATE photos SET status=?1", [status])
            .unwrap();
        fixture
            .execute("UPDATE photos SET media_key=NULL WHERE uid='200'", [])
            .unwrap();
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let client = mock_gp_client(&backend);

        // An unselected dedup alias is still blocked.
        assert_eq!(
            preview_photo_cleanup(&path, kind, vec![b.clone()])
                .unwrap()
                .actionable_count(),
            0
        );
        // A selected known media alias must not conceal a third, unselected row.
        let c = cleanup_fixture(&db, "300", "photo-c", "Album C", Some("dk-other"), "mk");
        fixture
            .execute("UPDATE photos SET status=?1", [status])
            .unwrap();
        assert_eq!(
            preview_photo_cleanup(&path, kind, vec![a.clone(), b.clone()])
                .unwrap()
                .actionable_count(),
            0
        );
        assert_eq!(
            preview_photo_cleanup(&path, kind, vec![a.clone(), b.clone(), c])
                .unwrap()
                .actionable_count(),
            0
        );
        fixture
            .execute("UPDATE photos SET media_key='other-mk' WHERE uid='300'", [])
            .unwrap();
        let reviewed = preview_photo_cleanup(&path, kind, vec![a.clone(), b.clone()]).unwrap();
        assert_eq!(reviewed.actionable_count(), 1);
        // Binding an unbound owner during review must not approve that new binding.
        db.albums.set_album_id("Album B", "new-binding").unwrap();
        assert!(matches!(
            apply_photo_cleanup_preview(&path, "", Some(&client), reviewed, None, false),
            Err(w2g_sync::maint::MaintError::Validation(_))
        ));
        db.albums.set_album_id("Album B", "").unwrap();
        fixture
            .execute(
                "UPDATE photos SET media_key='conflicting-mk' WHERE uid='200'",
                [],
            )
            .unwrap();
        assert_eq!(
            preview_photo_cleanup(&path, kind, vec![a.clone(), b.clone()])
                .unwrap()
                .actionable_count(),
            0
        );
        fixture
            .execute(
                "UPDATE photos SET media_key=NULL WHERE uid IN ('100','200')",
                [],
            )
            .unwrap();
        assert!(backend.archived.lock().unwrap().is_empty());
        assert!(backend.restored.lock().unwrap().is_empty());

        let approved = preview_photo_cleanup(&path, kind, vec![a, b]).unwrap();
        assert_eq!(approved.actionable_count(), 1);
        let receipt =
            apply_photo_cleanup_preview(&path, "", Some(&client), approved, None, false).unwrap();
        assert_eq!(
            (receipt.applied, receipt.skipped, receipt.failed),
            (2, 0, 0)
        );
        match kind {
            PhotoActionKind::Unarchive => {
                assert_eq!(
                    *backend.archived.lock().unwrap(),
                    [(vec!["dk".to_owned()], false)]
                );
            }
            PhotoActionKind::Restore => assert_eq!(*backend.restored.lock().unwrap(), ["dk"]),
            _ => unreachable!(),
        }
    }
}

#[test]
fn recovery_rejects_changed_destination_and_eligibility_before_any_rpc() {
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
    };

    for (kind, status) in [
        (PhotoActionKind::Unarchive, "uploaded"),
        (PhotoActionKind::Restore, "trashed"),
    ] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("recovery.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let target = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
        let fixture = rusqlite::Connection::open(&path).unwrap();
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let client = mock_gp_client(&backend);
        for change_destination in [true, false] {
            fixture
                .execute("UPDATE photos SET status=?1 WHERE uid='100'", [status])
                .unwrap();
            let approved = preview_photo_cleanup(&path, kind, vec![target.clone()]).unwrap();
            assert_eq!(approved.actionable_count(), 1);
            if change_destination {
                db.albums.set_album_id("Album A", "changed").unwrap();
            } else {
                fixture
                    .execute("UPDATE photos SET status='pending' WHERE uid='100'", [])
                    .unwrap();
            }
            assert!(matches!(
                apply_photo_cleanup_preview(&path, "", Some(&client), approved, None, false),
                Err(w2g_sync::maint::MaintError::Validation(_))
            ));
        }
        assert!(backend.archived.lock().unwrap().is_empty());
        assert!(backend.restored.lock().unwrap().is_empty());
    }
}

#[test]
fn selected_cleanup_rejects_media_aliases_and_stale_preview_before_any_rpc() {
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
    };

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("preview.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let a = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
    let unrelated = cleanup_fixture(
        &db,
        "201",
        "photo-other",
        "Album Other",
        Some("other"),
        "other",
    );
    let archive = preview_photo_cleanup(&path, PhotoActionKind::Archive, vec![a.clone()]).unwrap();
    db.albums.set_album_id("Album A", "rebound").unwrap();
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
    assert!(matches!(
        apply_photo_cleanup_preview(&path, "", Some(&gp), archive, None, false),
        Err(w2g_sync::maint::MaintError::Validation(_))
    ));

    let trash =
        preview_photo_cleanup(&path, PhotoActionKind::Trash, vec![a.clone(), unrelated]).unwrap();
    assert_eq!(trash.actionable_count(), 2);

    let alias = cleanup_fixture(&db, "200", "photo-b", "Album B", None, "mk");
    assert!(matches!(
        apply_photo_cleanup_preview(&path, "", Some(&gp), trash, None, false),
        Err(w2g_sync::maint::MaintError::Validation(_))
    ));
    let only = preview_photo_cleanup(&path, PhotoActionKind::Trash, vec![a.clone()]).unwrap();
    assert!(
        only.items()[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("Album B")
    );
    let both = preview_photo_cleanup(&path, PhotoActionKind::Archive, vec![a, alias]).unwrap();
    assert_eq!(both.actionable_count(), 0);
    assert_eq!(
        *backend.trashed.lock().unwrap(),
        Vec::<String>::new(),
        "unexpected Google Photos Trash RPCs"
    );
    assert_eq!(
        *backend.archived.lock().unwrap(),
        Vec::<(Vec<String>, bool)>::new(),
        "unexpected Google Photos Archive RPCs"
    );
}

#[test]
fn selected_cleanup_blocks_unselected_aliases_with_padded_dedup_or_media_keys() {
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
    };

    for (kind, dedup, media) in [
        (PhotoActionKind::Trash, " dk \t", "other-media"),
        (PhotoActionKind::Archive, "other-dedup", "\u{a0}mk\u{3000}"),
    ] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("padded-alias.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let selected = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
        let approved = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
        assert_eq!(approved.actionable_count(), 1);

        let hidden = cleanup_fixture(&db, "200", "hidden", "Album B", Some(dedup), media);
        let blocked = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
        assert_eq!(blocked.actionable_count(), 0);
        assert!(
            blocked.items()[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("Album B")
        );
        let both = preview_photo_cleanup(&path, kind, vec![hidden, selected]).unwrap();
        assert_eq!(both.actionable_count(), 0);

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
        assert!(matches!(
            apply_photo_cleanup_preview(&path, "", Some(&gp), approved, None, false),
            Err(w2g_sync::maint::MaintError::Validation(_))
        ));
        assert!(apply_photo_cleanup_preview(&path, "", Some(&gp), blocked, None, false).is_err());
        assert_eq!(
            *backend.trashed.lock().unwrap(),
            Vec::<String>::new(),
            "unexpected Google Photos Trash RPCs"
        );
        assert_eq!(
            *backend.archived.lock().unwrap(),
            Vec::<(Vec<String>, bool)>::new(),
            "unexpected Google Photos Archive RPCs"
        );
    }
}

#[test]
fn selected_cleanup_checks_the_effective_binding_even_without_other_album_photos() {
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
    };

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("shared-binding.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let selected = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
    for (album, uid) in [("Album B", "200"), ("Album C", "300")] {
        db.albums
            .upsert_album_entry(
                None,
                w2g_core::config_profiles::AlbumEntry::new(album, vec![uid.to_owned()]),
            )
            .unwrap();
    }
    db.albums.set_album_id("Album B", "id-Album A").unwrap();
    let kind = PhotoActionKind::Trash;
    let primary = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
    assert_eq!(primary.actionable_count(), 0);
    assert!(
        primary.items()[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("Album B")
    );

    // The photo is dated 2023. The old, shared primary is no longer its effective route.
    db.albums
        .upsert_album_shard("Album A", 2023, 2023, "target-year", false)
        .unwrap();
    let approved = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
    assert_eq!(approved.actionable_count(), 1);

    // Other slots still own their IDs, regardless of which year they serve.
    db.albums
        .upsert_album_shard("Album B", 2020, 2020, "target-year", false)
        .unwrap();
    db.albums.set_album_id("Album C", "target-year").unwrap();
    let blocked = preview_photo_cleanup(&path, kind, vec![selected]).unwrap();
    assert_eq!(blocked.actionable_count(), 0);
    let reason = blocked.items()[0].reason.as_deref().unwrap();
    assert!(reason.contains("Album B (shard starting in 2020)") && reason.contains("Album C"));

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
    assert!(matches!(
        apply_photo_cleanup_preview(&path, "", Some(&gp), approved, None, false),
        Err(w2g_sync::maint::MaintError::Validation(_))
    ));
    assert_eq!(
        *backend.trashed.lock().unwrap(),
        Vec::<String>::new(),
        "unexpected Google Photos Trash RPCs"
    );
}

#[test]
fn selected_cleanup_preserves_remote_acknowledgement_when_a_local_checkpoint_fails() {
    use w2g_sync::maint::photo_actions::{
        PHOTO_ACTION_BATCH_SIZE, PhotoActionKind, apply_photo_cleanup_preview,
        preview_photo_cleanup,
    };

    let batch = PHOTO_ACTION_BATCH_SIZE;
    for action in [PhotoActionKind::Trash, PhotoActionKind::Archive] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("receipt.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let album = "Receipt test";
        let uid = "82100";
        let entry = w2g_core::config_profiles::AlbumEntry::new(album, vec![uid.to_owned()]);
        db.albums.upsert_album_entry(None, entry).unwrap();
        db.albums.set_album_id(album, "fixture-album-id").unwrap();
        let photos: Vec<_> = (0..=2 * batch)
            .map(|i| {
                make_uploaded_dedup_photo(&format!("pid-{i:03}"), "post", &format!("dk-{i:03}"))
            })
            .collect();
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["post"],
                &photos,
                Some(album),
                &[PostRecord::new("post")],
            )
            .unwrap();
        let keys: Vec<_> = (0..photos.len())
            .map(|i| (uid.to_owned(), format!("pid-{i:03}")))
            .collect();
        let preview = preview_photo_cleanup(&path, action, keys.clone()).unwrap();
        assert_eq!(preview.actionable_count(), keys.len());
        let guard = rusqlite::Connection::open(&path).unwrap();
        guard.execute_batch(&format!(
            "CREATE TRIGGER synthetic_checkpoint_cut BEFORE INSERT ON photos WHEN NEW.pid='pid-{batch:03}' BEGIN SELECT RAISE(ABORT,'synthetic checkpoint cut'); END"
        )).unwrap();
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let client = mock_gp_client(&backend);
        let (result, log) = crate::support::capture_fixture_log(
            dir.path(),
            "selected_cleanup_persist_privacy",
            || apply_photo_cleanup_preview(&path, "", Some(&client), preview, None, false),
        );
        let receipt =
            result.expect("remote acknowledgement must survive a failed local checkpoint");
        let own_lines: Vec<_> = log
            .lines()
            .filter(|line| line.contains("regression=selected_cleanup_persist_privacy"))
            .collect();
        let failures: Vec<_> = own_lines
            .iter()
            .filter(|line| line.contains("event=photo_action_db_persist_failed"))
            .collect();
        assert_eq!(failures.len(), 1, "checkpoint failure must be logged");
        assert!(failures[0].contains(&format!("action={}", action.as_str())));
        assert!(failures[0].contains(&format!("persisted={batch}")));
        assert!(failures[0].contains(&format!("remote_acknowledged={batch}")));
        assert!(failures[0].contains("synthetic checkpoint cut"));
        assert!(own_lines.iter().all(|line| {
            !line.contains("remote_keys=")
                && photos
                    .iter()
                    .all(|photo| !line.contains(photo.dedup_key.as_deref().unwrap()))
        }));
        assert!(!receipt.is_successful());
        assert_eq!(
            (receipt.applied, receipt.failed, receipt.skipped),
            (batch, batch, 1)
        );
        let observed: Vec<_> = match action {
            PhotoActionKind::Archive => {
                let calls = backend.archived.lock().unwrap();
                assert_eq!(calls.len(), 2);
                assert!(calls.iter().all(|(_, archive)| *archive));
                assert_eq!(backend.trash_calls.load(Ordering::Relaxed), 0);
                calls
                    .iter()
                    .flat_map(|(keys, _)| keys.iter().cloned())
                    .collect()
            }
            PhotoActionKind::Trash => {
                assert_eq!(backend.trash_calls.load(Ordering::Relaxed), 2);
                assert!(backend.archived.lock().unwrap().is_empty());
                backend.trashed.lock().unwrap().clone()
            }
            _ => unreachable!(),
        };
        assert_eq!(
            observed,
            (0..2 * batch)
                .map(|i| format!("dk-{i:03}"))
                .collect::<Vec<_>>()
        );
        let persisted = w2g_db::ReadOnlyDb::open(&path).unwrap();
        for (i, (owner, pid)) in keys.iter().enumerate() {
            let local = persisted
                .query_photo_detail(owner, pid)
                .unwrap()
                .unwrap()
                .item;
            match action {
                PhotoActionKind::Archive => assert_eq!(local.last_error.is_some(), i < batch),
                PhotoActionKind::Trash => assert_eq!(local.status == "trashed", i < batch),
                _ => unreachable!(),
            }
            let item = &receipt.items[i];
            let expected = if i < batch {
                "applied"
            } else if i < 2 * batch {
                "acknowledged_unrecorded"
            } else {
                "skipped"
            };
            assert_eq!(serde_json::to_value(item.outcome).unwrap(), expected);
            if (batch..2 * batch).contains(&i) {
                assert!(item.status.is_none());
                assert!(
                    item.reason
                        .as_ref()
                        .unwrap()
                        .contains("synthetic checkpoint cut")
                );
            } else if i == 2 * batch {
                assert_eq!(
                    item.reason.as_deref(),
                    Some("not_sent_after_checkpoint_failure")
                );
            }
        }
    }
}
