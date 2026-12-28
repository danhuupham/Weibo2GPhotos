#[test]
fn commit_checks_selected_owners_before_mutated_upload_retirement_and_metadata() {
    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(dir.path(), vec![]);
    let album = "Shared";
    let index = AlbumHashIndex::with_defaults(album);
    for (uid, pid, media, key, hash) in [
        ("100", "solo", "solo-media", "solo-key", 1),
        ("100", "alias-old", "alias-media", "alias-key", 2),
        ("200", "alias-peer", "alias-media", "peer-alias-key", 3),
        (
            "200",
            "identical-peer",
            "winning-media",
            "peer-winner-key",
            4,
        ),
        ("200", "peer", "peer-media", "peer-key", 5),
    ] {
        let record = make_uploaded_record(pid, pid, media, key, Some(hash), None);
        db.photos
            .record_batch_sync(uid, 1, &[pid], &[record], Some(album), &[])
            .unwrap();
        index.register(pid, hash, Some(uid));
    }

    db.albums.set_album_id(album, "bound-id").unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    *backend.fixed_media_key.lock().unwrap() = Some("winning-media".to_owned());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let _guard = gp.begin_album_bindings().unwrap();
    gp.ensure_album_destination(album, None, "bound-id", None)
        .unwrap();
    let selected = ["100".to_owned()];
    let mut committer = make_committer(&gp, &db, Some(&index), None);
    committer.selected_album_uids = Some(&selected);
    // Simulate the batch arriving at commit with stale displacement candidates.
    let mut winner = make_matched_result(
        "new",
        "winner",
        "winner.jpg",
        make_patterned_jpeg(64, 64, 8),
        None,
        95.0,
    );
    winner.displaced = [
        ("100", "solo", "solo-media", "solo-key"),
        ("100", "alias-old", "alias-media", "alias-key"),
        ("200", "identical-peer", "winning-media", "peer-winner-key"),
        ("200", "peer", "peer-media", "peer-key"),
    ]
    .map(|(uid, pid, media, key)| DisplacedPhoto {
        uid: uid.to_owned(),
        pid: pid.to_owned(),
        media_key: media.to_owned(),
        dedup_key: key.to_owned(),
    })
    .into();
    let mut post = PostRecord::new("new");
    post.content = Some("Synthetic winner caption".to_owned());
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: album,
            batch_num: 2,
            seen_posts: &["new".to_owned()],
            results: &[winner],
            post_records: &[post],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: Some(1.0),
        },
        &mut SyncStats::default(),
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded, 1);
    // A foreign identical winner is not a reason to upload a second, mutated copy.
    assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        &["solo-key"]
    );
    assert!(backend.captioned_items.lock().unwrap().is_empty());
    assert!(backend.favorited_keys.lock().unwrap().is_empty());
    let new = db.query_photo_detail("100", "winner").unwrap().unwrap();
    assert_eq!(new.item.status, "uploaded");
    assert_eq!(new.media_key.as_deref(), Some("winning-media"));
    for (pid, hash) in [("alias-peer", 3), ("identical-peer", 4), ("peer", 5)] {
        assert_eq!(
            db.query_photo_detail("200", pid)
                .unwrap()
                .unwrap()
                .item
                .status,
            "uploaded"
        );
        assert_eq!(index.get_hash(pid, Some("200")), Some(hash));
    }
    assert_eq!(index.get_hash("solo", Some("100")), None);
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        vec![(
            "100".to_owned(),
            "alias-old".to_owned(),
            "alias-key".to_owned()
        )]
    );
}

#[test]
fn live_retirement_keeps_other_album_alias_pending_but_trashes_the_unshared_item() {
    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(dir.path(), vec![]);
    for (uid, album, pid, media, key) in [
        ("100", "Selected", "old", "shared-media", "selected-key"),
        ("200", "Outside", "alias", "shared-media", "outside-key"),
        ("100", "Selected", "solo", "solo-media", "solo-key"),
    ] {
        let photo = make_uploaded_record(pid, pid, media, key, None, None);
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
    let pending = format!("{DISPLACED_TRASH_PENDING_PREFIX}Outside replacement");
    db.photos
        .mark_replaced_batch(&[("200", "alias")], &pending)
        .unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let _guard = gp.begin_album_bindings().unwrap();
    gp.ensure_album_destination("Selected", None, "selected-id", None)
        .unwrap();
    let displaced = [
        ("old", "selected-key", "shared-media"),
        ("solo", "solo-key", "solo-media"),
    ]
    .map(|(pid, key, media)| DisplacedPhoto {
        uid: "100".to_owned(),
        pid: pid.to_owned(),
        dedup_key: key.to_owned(),
        media_key: media.to_owned(),
    });

    retire_displaced_items(&gp, &db, &displaced, "Selected", None, None, None, true).unwrap();
    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        &["solo-key"]
    );
    let pending: HashSet<_> = db
        .photos
        .pending_displaced_trash_targets()
        .unwrap()
        .into_iter()
        .map(|(_, _, key)| key)
        .collect();
    assert_eq!(
        pending,
        HashSet::from(["selected-key".to_owned(), "outside-key".to_owned()])
    );
}

#[test]
fn displaced_trash_keeps_uploaded_dedup_and_media_aliases() {
    for key in [Some("dk_shared"), Some("other-dedup"), None] {
        assert_uploaded_alias_prevents_trash(key);
    }
}

fn assert_uploaded_alias_prevents_trash(active_key: Option<&str>) {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );

    let old_rec = make_uploaded_record("old_p", "old_post", "MK_SHARED", "dk_shared", None, None);
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["old_post".to_owned()],
            &[old_rec],
            Some("Alb"),
            &[PostRecord::new("old_post")],
        )
        .unwrap();
    let mut active_rec =
        make_uploaded_record("active_p", "active_post", "MK_SHARED", "", None, None);
    active_rec.dedup_key = active_key.map(str::to_owned);
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["active_post".to_owned()],
            &[active_rec],
            Some("Alb"),
            &[PostRecord::new("active_post")],
        )
        .unwrap();

    let pending_note =
        format!("{DISPLACED_TRASH_PENDING_PREFIX}Replaced by higher-quality duplicate in Alb");
    assert_eq!(
        db.photos
            .mark_replaced_batch(&[("200", "old_p")], &pending_note)
            .unwrap(),
        1
    );

    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let trashed = trash_displaced_targets(
        &gp,
        &db,
        &[TrashTarget {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "dk_shared".to_owned(),
        }],
        "displaced in Alb",
        "Displaced in Alb",
        None,
    )
    .unwrap();

    assert_eq!(trashed, 0);
    assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        Vec::<(String, String, String)>::new()
    );
    let old_detail = db.query_photo_detail("200", "old_p").unwrap().unwrap().item;
    assert_eq!(old_detail.status, "duplicate");
    assert_eq!(
        old_detail.last_error.as_deref(),
        Some("Replaced by higher-quality duplicate in Alb")
    );
}
