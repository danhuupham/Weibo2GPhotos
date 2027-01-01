#[test]
fn a_watch_event_cannot_enlarge_a_scheduled_or_explicit_account_scope() {
    let (dir, db) = fixture();
    let media = Arc::new(MockMedia::default());
    for (uid, pid, color) in [
        ("101", "first", 15),
        ("101", "unrelated", 35),
        ("202", "sibling", 65),
        ("303", "peer", 90),
    ] {
        seed(&db, &media, uid, pid, color);
    }
    // Targeted Watch may retire newly displaced winners, not the old startup backlog.
    let old = crate::support::make_uploaded_record(
        "old_receipt",
        "old_receipt",
        "mk_old",
        "dk_old",
        None,
        None,
    );
    db.photos
        .record_batch_sync("101", 1, &["old_receipt"], &[old], Some(SHARED), &[])
        .unwrap();
    let note = format!("{}Replaced", w2g_db::DISPLACED_TRASH_PENDING_PREFIX);
    db.photos
        .mark_replaced_batch(&[("101", "old_receipt")], &note)
        .unwrap();
    let receipts = db.photos.pending_displaced_trash_targets().unwrap();
    let args = select(Some(SHARED), Some("101"));
    assert!(inspect_sync_plan(&args, dir.path(), PlanOrigin::Watch).is_err());
    let scheduled = inspect_sync_plan(&args, dir.path(), PlanOrigin::Schedule).unwrap();
    assert_eq!(scheduled.origin, PlanOrigin::Schedule);
    assert_eq!(scheduled.albums[0].uids, ["101"]);
    let events = [("101", "first"), ("202", "sibling"), ("303", "peer")];
    let windows = events
        .into_iter()
        .map(|(uid, post)| {
            (
                uid.into(),
                PendingAttempts {
                    max_attempts: 2,
                    fresh_posts: HashSet::from([post.to_owned()]),
                },
            )
        })
        .collect::<PendingAttemptsByUid>();
    let options = SyncRunOptions {
        trigger_name: Some("watch"),
        origin: PlanOrigin::Watch,
        pending_attempts_by_uid: Some(windows),
        skip_discovery: true,
        skip_startup_metadata: true,
        ..Default::default()
    };
    let exact = inspect_sync_plan_with_options(&args, dir.path(), &options).unwrap();
    assert_eq!(exact.albums[0].uids, ["101"]);
    assert_eq!(exact.albums[0].pending_rows, Some(1));
    assert_eq!(exact.exclusions, ["202", "303"]);
    let windows = exact.watch_windows.as_ref().unwrap();
    assert_eq!(
        windows.keys().map(String::as_str).collect::<Vec<_>>(),
        ["101"]
    );
    let reviewed = windows.get("101").unwrap();
    assert_eq!(reviewed.max_attempts, 2);
    assert_eq!(
        reviewed
            .fresh_posts
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["first"]
    );
    assert_action(
        &exact.albums[0],
        PlanOperation::DrainBacklog,
        true,
        PlanDecision::Conditional,
        PlanReason::WatchAttempts,
    );
    assert_action(
        &exact.albums[0],
        PlanOperation::Discover,
        false,
        PlanDecision::Blocked,
        PlanReason::DiscoveryDisabled,
    );
    let backend = Arc::new(MockRpcBackend::default());
    let stats = execute_with_options(dir.path(), &args, &db, &media, &backend, options).unwrap();
    assert_eq!(stats.uploaded, 1);
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        receipts
    );
    assert_eq!(
        db.query_photo_detail("101", "first")
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );
    for (uid, pid) in [("101", "unrelated"), ("202", "sibling"), ("303", "peer")] {
        let row = db.query_photo_detail(uid, pid).unwrap().unwrap();
        assert_eq!(row.item.status, "pending");
        assert_eq!(row.item.attempts, 0);
    }
    let attachments = backend.added_to_album.lock().unwrap();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].0, SHARED_ID);
}

fn replace_test_binding(db: &SyncDatabase, primary: &str, shard: Option<(i32, &str)>) {
    let shards = shard
        .into_iter()
        .map(|(end_year, id)| w2g_db::AlbumShardRecord {
            start_year: 2020,
            end_year,
            album_id: id.to_owned(),
            sort_synced: false,
        })
        .collect::<Vec<_>>();
    db.albums
        .replace_album_shards_and_primary(SHARED, primary, false, &shards)
        .unwrap();
}

#[test]
fn binding_change_while_verification_is_paused_cannot_redirect_an_attachment() {
    for (primary_after, before_shard, after_shard) in [
        ("replacement-primary", None, None),
        (SHARED_ID, None, Some((2024, "new-shard"))),
        (
            SHARED_ID,
            Some((2024, "old-shard")),
            Some((2024, "new-shard")),
        ),
        (SHARED_ID, Some((2024, "old-shard")), None),
        (
            SHARED_ID,
            Some((2024, "old-shard")),
            Some((2025, "old-shard")),
        ),
    ] {
        let (dir, db) = fixture();
        if let Some((end_year, id)) = before_shard {
            db.albums
                .upsert_album_shard(SHARED, 2020, end_year, id, false)
                .unwrap();
        }
        let args = select(Some(SHARED), Some("101"));
        let preview = inspect(dir.path(), &args);
        assert_eq!(
            preview.albums[0]
                .destination
                .shards
                .iter()
                .map(|s| (s.start_year, s.end_year, s.remote_id.as_str()))
                .collect::<Vec<_>>(),
            before_shard
                .into_iter()
                .map(|(end, id)| (2020, end, id))
                .collect::<Vec<_>>()
        );
        let media = Arc::new(MockMedia::default());
        seed(&db, &media, "101", "first", 11);
        let backend = Arc::new(MockRpcBackend::default());
        let (entered_check, release_check) = backend.pause_next_collection();
        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(|| execute(dir.path(), &args, &db, &media, &backend));
            entered_check
                .recv_timeout(Duration::from_secs(15))
                .expect("worker never began checking the reviewed destination");
            replace_test_binding(&db, primary_after, after_shard);
            release_check.send(()).unwrap();
            worker.join().unwrap()
        });
        assert!(
            result.is_err(),
            "accepted concurrent binding change: {primary_after} {before_shard:?} -> {after_shard:?}"
        );
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.created_albums.lock().unwrap().is_empty());
        let row = db.query_photo_detail("101", "first").unwrap().unwrap();
        assert_eq!(row.item.status, "pending");
        assert!(row.media_key.is_none());
        assert_eq!(
            db.albums.get_album_id(SHARED).unwrap().as_deref(),
            Some(primary_after)
        );
        assert_eq!(
            db.albums
                .get_album_shards(SHARED)
                .unwrap()
                .iter()
                .map(|s| (s.end_year, s.album_id.as_str()))
                .collect::<Vec<_>>(),
            after_shard.into_iter().collect::<Vec<_>>()
        );
    }
}

#[test]
fn route_changed_after_remote_library_commit_retains_receipt_and_retries_current_route() {
    for (primary_after, before_shard, after_shard, target_after) in [
        (
            SHARED_ID,
            Some((2024, "year-id")),
            Some((2023, "year-id")),
            SHARED_ID,
        ),
        (SHARED_ID, Some((2024, "year-id")), None, SHARED_ID),
        (SHARED_ID, None, Some((2024, "new-year-id")), "new-year-id"),
        (
            SHARED_ID,
            Some((2024, "year-id")),
            Some((2024, "new-year-id")),
            "new-year-id",
        ),
        ("new-primary", None, None, "new-primary"),
    ] {
        let (dir, db) = fixture();
        if let Some((end, id)) = before_shard {
            db.albums
                .upsert_album_shard(SHARED, 2020, end, id, false)
                .unwrap();
        }
        let media = Arc::new(MockMedia::default());
        // The stored year is precisely on the original route's end-year.
        db.discovery
            .record_discovery_page(
                "101",
                &["repost".to_owned()],
                &[PendingPhoto::new(
                    "repost",
                    "repost",
                    Some("2024-06-01T00:00:00Z".to_owned()),
                    1,
                    1,
                )],
                None,
                true,
                &[PostRecord::new("repost")],
            )
            .unwrap();
        media.originals.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/large/repost.jpg".to_owned(),
            Ok(Some(make_patterned_jpeg(160, 160, 17))),
        );
        let args = select(Some(SHARED), Some("101"));
        let backend = Arc::new(MockRpcBackend::default());
        let receipt_key = "provider-confirmed-key";
        *backend.fixed_media_key.lock().unwrap() = Some(receipt_key.to_owned());
        let (observed, resume) = backend.pause_next_commit_reply();
        let (result, intended_dedup) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| execute(dir.path(), &args, &db, &media, &backend));
            observed
                .recv_timeout(Duration::from_secs(15))
                .expect("actual Stage 2 did not reach its reply boundary");
            assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
            let Some(w2g_db::PendingUpload::Reconcile { dedup_key }) =
                db.photos.pending_upload("101", "repost").unwrap()
            else {
                panic!(
                    "Stage 2 has not replied, so SQLite must hold only the reconciliable hash intent"
                );
            };
            assert_ne!(dedup_key, "");
            replace_test_binding(&db, primary_after, after_shard);
            resume.send(()).unwrap();
            (worker.join().unwrap(), dedup_key)
        });

        assert!(
            result.is_err(),
            "a run reused changed route: {before_shard:?} → {after_shard:?}"
        );
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.removed_items.lock().unwrap().is_empty());
        assert!(backend.created_albums.lock().unwrap().is_empty());
        let Some(w2g_db::PendingUpload::Attach {
            media_key,
            dedup_key: Some(key),
        }) = db.photos.pending_upload("101", "repost").unwrap()
        else {
            panic!("failed routing after Stage 2 must preserve the committed receipt");
        };
        assert_eq!(media_key, receipt_key);
        assert_eq!(key, intended_dedup);
        assert_eq!(
            db.query_photo_detail("101", "repost")
                .unwrap()
                .unwrap()
                .item
                .status,
            "pending"
        );

        // The next explicit run may use the new binding. The one confirmed
        // upload must be recovered from SQLite instead of creating another.
        let plan = inspect(dir.path(), &args);
        assert_eq!(plan.albums[0].pending_rows, Some(1));
        assert_eq!(
            plan.albums[0].destination.primary_id.as_deref(),
            Some(primary_after)
        );
        let retry = execute(dir.path(), &args, &db, &media, &backend).unwrap();
        assert_eq!(retry.uploaded, 1);
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        assert_eq!(
            backend.added_to_album.lock().unwrap().as_slice(),
            &[(target_after.to_owned(), vec![receipt_key.to_owned()])]
        );
        assert!(backend.removed_items.lock().unwrap().is_empty());
        let uploaded = db.query_photo_detail("101", "repost").unwrap().unwrap();
        assert_eq!(uploaded.item.status, "uploaded");
        assert_eq!(uploaded.media_key.as_deref(), Some(receipt_key));
        assert_eq!(uploaded.dedup_key.as_deref(), Some(key.as_str()));
    }
}
