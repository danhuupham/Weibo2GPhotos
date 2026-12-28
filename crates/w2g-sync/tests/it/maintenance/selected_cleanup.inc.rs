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
