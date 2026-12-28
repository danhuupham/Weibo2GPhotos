#[test]
fn commit_prepared_group_commits_multiple_albums_in_one_rpc_and_attaches_each() {
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (ctx, post_batch, backend, group) = setup_four_album_group(dir.path(), false);
    ctx.db.albums.set_album_id("Alb0", "existing_0").unwrap();
    ctx.db.albums.set_album_id("Alb1", "existing_1").unwrap();

    commit_prepared_group(&ctx, group).unwrap();

    // All 12 items across 4 albums share one commit_uploads RPC.
    assert_eq!(
        backend.commit_uploads_sizes.lock().unwrap().as_slice(),
        &[12]
    );
    let created = backend.created_with_keys.lock().unwrap().clone();
    assert_eq!(created.len(), 2);
    for (_, keys) in &created {
        assert_eq!(keys.len(), 3);
    }
    let added = backend.inner.added_to_album.lock().unwrap().clone();
    assert_eq!(added.len(), 2);
    for (_, keys) in &added {
        assert_eq!(keys.len(), 3);
    }

    assert_eq!(ctx.snapshot_stats().uploaded, 12);
    assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 0);
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
            assert_eq!(alb.stats.uploaded, 3);
        }
    });
    post_batch.close(Duration::from_secs(2));
}

#[test]
fn grouped_reposts_use_only_their_own_album_history() {
    use crate::support::make_uploaded_dedup_photo;
    use w2g_gphotos::uploader::UploadItem;
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
    group.batches.truncate(2);
    let key = UploadItem::new("same", b"same".to_vec(), None, None, None).dedup_key();
    *backend.inner.fixed_media_key.lock().unwrap() = Some(key.clone());
    for (i, batch) in group.batches.iter_mut().enumerate() {
        let album = &batch.album_name;
        let primary = format!("main-{i}");
        let shard = format!("old-{i}");
        ctx.db.albums.set_album_id(album, &primary).unwrap();
        ctx.db
            .albums
            .upsert_album_shard(album, 2019, 2019, &shard, true)
            .unwrap();
        let mut members = backend.inner.album_members.lock().unwrap();
        members.insert(primary, HashSet::new());
        members.insert(shard, HashSet::new());
        batch.results.truncate(1);
        let result = &mut batch.results[0];
        result.data = Some(Arc::from(b"same".as_slice()));
        result.cand.created_at = parse_offset_datetime("2019-06-01T00:00:00Z");
    }
    // The first album already has the item under a different media key in a newer post.
    let mut photo = make_uploaded_dedup_photo("original", "previous", &key);
    photo.taken_at = Some("2025-06-01T00:00:00Z".into());
    ctx.db
        .photos
        .record_batch_sync(
            "u0",
            1,
            &["previous"],
            &[photo],
            Some("Alb0"),
            &[PostRecord::new("previous")],
        )
        .unwrap();
    backend
        .inner
        .album_members
        .lock()
        .unwrap()
        .get_mut("main-0")
        .unwrap()
        .insert(key.clone());
    commit_prepared_group(&ctx, group).unwrap();
    worker.close(Duration::from_secs(2));
    assert_eq!(*backend.commit_uploads_sizes.lock().unwrap(), [2]);
    assert_eq!(
        *backend.inner.added_to_album.lock().unwrap(),
        [("old-1".to_owned(), vec![key.clone()])]
    );
    let members = backend.inner.album_members.lock().unwrap();
    assert!(members["main-0"].contains(&key));
    assert!(members["old-0"].is_empty());
    assert!(members["old-1"].contains(&key));
    assert_eq!(ctx.snapshot_stats().uploaded, 2);
}

#[test]
fn grouped_attach_failures_only_count_the_failed_albums_once() {
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    // One existing album attaches during settlement, two can preattach in parallel.
    for existing in [1, 2] {
        let dir = TempDir::new().unwrap();
        let (ctx, post_batch, backend, group) = setup_four_album_group(dir.path(), false);
        for i in 0..existing {
            ctx.db
                .albums
                .set_album_id(&format!("Alb{i}"), &format!("existing_{i}"))
                .unwrap();
        }
        backend
            .inner
            .fail_album_attach
            .store(true, Ordering::SeqCst);
        let err = commit_prepared_group(&ctx, group).unwrap_err();
        assert!(!err.is_google_auth_expired());
        for i in 0..4 {
            for j in 0..3 {
                let detail = ctx
                    .db
                    .query_photo_detail(&format!("u{i}"), &format!("pid_{i}_{j}"))
                    .unwrap()
                    .unwrap();
                assert_eq!(detail.item.attempts, i64::from(i < existing));
                assert_eq!(
                    detail.item.status,
                    if i < existing { "pending" } else { "uploaded" }
                );
            }
        }
        post_batch.close(Duration::from_secs(2));
    }
}

fn trash_sibling(db: &w2g_db::SyncDatabase, key: String) {
    let mut trashed = w2g_db::PhotoRecord::new(
        "other_pid",
        "other_post",
        w2g_core::models::PhotoStatus::Trashed,
    );
    trashed.dedup_key = Some(key);
    trashed.media_key = Some("trashed-key".to_owned());
    db.photos
        .record_batch_sync("other", 1, &["other_post"], &[trashed], Some("Other"), &[])
        .unwrap();
}

#[test]
fn grouped_commit_excludes_content_trashed_since_screening() {
    use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;
    use w2g_gphotos::uploader::stage_batch_upload;
    use w2g_sync::commit::batch::collect_upload_items;
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    for (albums, in_flight) in [(1, false), (4, false), (1, true), (4, true)] {
        let dir = TempDir::new().unwrap();
        let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
        group.batches.truncate(albums);
        let items: Vec<_> = group
            .batches
            .iter()
            .flat_map(|batch| collect_upload_items(&batch.results))
            .collect();
        let staged = stage_batch_upload(&ctx.gp_client, &items, 1, true, None).unwrap();
        if in_flight {
            *backend.trash_during_commit.lock().unwrap() = Some(Arc::clone(&ctx.db));
        } else {
            trash_sibling(
                &ctx.db,
                sha1_bytes_to_dedup_key(&staged.staged.staged_commits[0].sha1_hash),
            );
        }
        group.staged = Some(staged);
        ctx.db.albums.set_album_id("Alb0", "existing_0").unwrap();

        commit_prepared_group(&ctx, group).unwrap();
        let committed = backend.inner.committed_items.lock().unwrap();
        assert_eq!(committed.len(), items.len() - usize::from(!in_flight));
        assert_eq!(
            committed.iter().any(|(name, _)| *name == items[0].filename),
            in_flight
        );
        let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
        assert_eq!(row.item.status, "trashed");
        let attached = backend.inner.added_to_album.lock().unwrap();
        let keys = &attached
            .iter()
            .find(|(id, _)| id == "existing_0")
            .unwrap()
            .1;
        assert_eq!(keys.len(), 2);
        assert!(row.media_key.is_none_or(|key| !keys.contains(&key)));
        let stats = ctx.snapshot_stats();
        assert_eq!(stats.uploaded, (items.len() - 1) as u64);
        assert_eq!(stats.failed, 0);
        worker.close(Duration::from_secs(2));
    }
}

#[test]
fn ambiguous_upload_selection_fails_before_any_commit() {
    use w2g_gphotos::uploader::stage_batch_upload;
    use w2g_sync::commit::batch::collect_upload_items;
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    for conflict in ["filename", "identity", "ticket"] {
        let dir = TempDir::new().unwrap();
        let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
        match conflict {
            "filename" => {
                group.batches[1].results[0].filename = group.batches[0].results[0].filename.clone();
            }
            "identity" => {
                group.batches[0].results[1].cand.pid = group.batches[0].results[0].cand.pid.clone();
            }
            _ => {
                group.batches.truncate(1);
                let items = collect_upload_items(&group.batches[0].results);
                let mut staged = stage_batch_upload(&ctx.gp_client, &items, 1, true, None).unwrap();
                staged.staged.staged_commits[0].sha1_hash[0] ^= 1;
                group.staged = Some(staged);
            }
        }
        let err = commit_prepared_group(&ctx, group).unwrap_err();
        assert!(
            matches!(err, w2g_sync::error::SyncError::InvalidInput(_)),
            "{err}"
        );
        assert!(backend.inner.committed_items.lock().unwrap().is_empty());
        assert!(
            ctx.db
                .photos
                .pending_upload("u0", "pid_0_0")
                .unwrap()
                .is_none()
        );
        worker.close(Duration::from_secs(2));
    }
}

#[test]
fn single_and_group_checkpoint_all_keys_before_first_attach() {
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    for albums in [1, 4] {
        let dir = TempDir::new().unwrap();
        let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
        group.batches.truncate(albums);
        for i in 0..albums {
            ctx.db
                .albums
                .set_album_id(&format!("Alb{i}"), &format!("existing_{i}"))
                .unwrap();
        }
        *backend.check_before_attach.lock().unwrap() = Some((Arc::clone(&ctx.db), albums));
        commit_prepared_group(&ctx, group).unwrap();
        assert!(backend.check_before_attach.lock().unwrap().is_none());
        worker.close(Duration::from_secs(2));
    }
}

#[test]
fn lost_commit_reply_reconciles_before_retry_after_restart() {
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    for album_count in [1, 4] {
        let dir = TempDir::new().unwrap();
        let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
        group.batches.truncate(album_count);
        backend
            .inner
            .lose_commit_reply_from_call
            .store(1, Ordering::SeqCst);
        let err = commit_prepared_group(&ctx, group).unwrap_err();
        assert!(err.is_google_auth_expired());
        assert_eq!(
            backend.inner.committed_items.lock().unwrap().len(),
            3 * album_count
        );
        worker.close(Duration::from_secs(2));
        drop(worker);
        drop(ctx);

        for lookup_fails in [true, false] {
            let (ctx, worker, retry, mut group) = setup_four_album_group(dir.path(), false);
            group.batches.truncate(album_count);
            retry
                .inner
                .fail_hash_lookup
                .store(lookup_fails, Ordering::SeqCst);
            retry
                .inner
                .existing_by_hash
                .lock()
                .unwrap()
                .clone_from(&backend.inner.existing_by_hash.lock().unwrap());
            let result = commit_prepared_group(&ctx, group);
            assert!(retry.inner.committed_items.lock().unwrap().is_empty());
            let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
            if lookup_fails {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("hash lookup unavailable")
                );
                assert_eq!(row.item.status, "pending");
                assert!(row.dedup_key.is_some() && row.media_key.is_none());
            } else {
                result.unwrap();
                assert_eq!(ctx.snapshot_stats().uploaded as usize, 3 * album_count);
                assert_eq!(row.item.status, "uploaded");
                assert!(
                    backend
                        .inner
                        .existing_by_hash
                        .lock()
                        .unwrap()
                        .values()
                        .any(|key| Some(key) == row.media_key.as_ref())
                );
            }
            worker.close(Duration::from_secs(2));
        }
    }
}

#[test]
fn ambiguous_album_leaves_photo_retries_available_and_reuses_committed_keys() {
    use w2g_gphotos::rpc::protocol::AlbumItem;
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let destination = |id: &str| AlbumItem {
        album_id: id.to_owned(),
        title: "Alb0".to_owned(),
        cover_photo_id: None,
    };
    let dir = TempDir::new().unwrap();
    let mut confirmed_key = None;
    // A fresh client each time models another sync run or Watch poll.
    for poll in 0..4 {
        let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
        backend
            .listed_albums
            .lock()
            .unwrap()
            .extend([destination("intended_id"), destination("other_id")]);
        if poll > 0 {
            group.batches.truncate(1);
        }

        let err = commit_prepared_group(&ctx, group).unwrap_err();
        assert!(err.to_string().contains("exact title"));
        let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
        assert_eq!(row.item.status, "pending");
        assert_eq!(row.item.attempts, 0);
        assert!(row.dedup_key.is_some());
        if poll == 0 {
            assert_eq!(
                backend.commit_uploads_sizes.lock().unwrap().as_slice(),
                &[12]
            );
            confirmed_key = row.media_key;
            assert!(confirmed_key.is_some());
            let good = ctx.db.query_photo_detail("u1", "pid_1_0").unwrap().unwrap();
            assert_eq!(good.item.status, "uploaded");
        } else {
            assert_eq!(row.media_key, confirmed_key);
            assert!(backend.commit_uploads_sizes.lock().unwrap().is_empty());
        }
        assert!(
            backend
                .created_with_keys
                .lock()
                .unwrap()
                .iter()
                .all(|(title, _)| title != "Alb0")
        );
        assert!(backend.inner.added_to_album.lock().unwrap().is_empty());
        worker.close(Duration::from_secs(2));
    }

    let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
    group.batches.truncate(1);
    backend
        .listed_albums
        .lock()
        .unwrap()
        .push(destination("intended_id"));
    commit_prepared_group(&ctx, group).unwrap();
    let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
    assert_eq!(row.item.status, "uploaded");
    assert_eq!(row.item.attempts, 0);
    assert_eq!(row.media_key, confirmed_key);
    let calls = backend.inner.added_to_album.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "intended_id");
    assert!(calls[0].1.contains(&confirmed_key.unwrap()));
    drop(calls);
    assert!(backend.commit_uploads_sizes.lock().unwrap().is_empty());
    assert!(backend.created_with_keys.lock().unwrap().is_empty());
    worker.close(Duration::from_secs(2));
}

#[test]
fn commit_prepared_group_attach_pending_album_settles_without_reupload() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;

    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (ctx, post_batch, backend, group) = setup_four_album_group(dir.path(), false);

    // Alb0's three photos were committed to the library by an earlier run whose
    // album attach failed; their keys are tagged attach-pending in the DB.
    let mut seeded = Vec::new();
    for j in 0..3 {
        let mut rec = PhotoRecord::new(format!("pid_0_{j}"), "post_0", PhotoStatus::Pending);
        rec.filename = Some(format!("u0-ppost_0-i{j:02}.jpg"));
        rec.media_key = Some(format!("mk-rec-0_{j}"));
        rec.dedup_key = Some(format!("dk-rec-0_{j}"));
        rec.last_error = Some("attach-pending".to_owned());
        seeded.push(rec);
    }
    ctx.db
        .photos
        .record_batch_sync(
            "u0",
            1,
            &["post_0".to_owned()],
            &seeded,
            Some("Alb0"),
            &[PostRecord::new("post_0")],
        )
        .unwrap();

    commit_prepared_group(&ctx, group).unwrap();

    // No shared 12-item grouped commit: Alb0 attaches its recovered keys directly and
    // only Alb1..Alb3 upload, one 3-item commit each.
    assert_eq!(
        backend.commit_uploads_sizes.lock().unwrap().as_slice(),
        &[3, 3, 3]
    );
    assert_eq!(backend.inner.committed_items.lock().unwrap().len(), 9);
    let created = backend.created_with_keys.lock().unwrap().clone();
    let alb0_keys = created
        .iter()
        .find(|(name, _)| name == "Alb0")
        .map(|(_, keys)| keys.clone())
        .expect("Alb0 album must be created from recovered keys");
    assert_eq!(
        alb0_keys,
        vec![
            "mk-rec-0_0".to_owned(),
            "mk-rec-0_1".to_owned(),
            "mk-rec-0_2".to_owned()
        ]
    );

    let done = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
    assert_eq!(done.item.status, "uploaded");
    assert_eq!(done.media_key.as_deref(), Some("mk-rec-0_0"));
    assert!(done.item.last_error.is_none());
    assert_eq!(ctx.snapshot_stats().uploaded, 12);
    assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 0);
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
        }
    });
    post_batch.close(Duration::from_secs(2));
}

#[test]
fn commit_prepared_group_preuploaded_persists_keys_and_enqueues_repair_before_attach() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;

    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (mut ctx, post_batch, backend, mut group) = setup_four_album_group(dir.path(), false);
    Arc::get_mut(&mut ctx).unwrap().split_threshold = 20;
    backend.auth_expire_on_create.store(true, Ordering::SeqCst);

    // Alb1 already has a 2024-2028 shard plus uploaded items in covered years; one new
    // 2023 item makes its layout drift, so the Preuploaded arm must enqueue a repair
    // job (never execute inline) before attaching.
    ctx.db
        .albums
        .upsert_album_shard("Alb1", 2024, 2028, "shard-2024-2028", false)
        .unwrap();
    // Seed 10 items in 2020 plus 10 in 2026 so the rebalance plan at split_threshold = 20
    // packs a real shard to create without inserting 18,000 rows in the test DB.
    let mut seeded = Vec::with_capacity(20);
    for (year, base_ts) in [(2020_i64, 1_577_836_800.0), (2026, 1_767_225_600.0)] {
        for i in 0..10 {
            let pid = format!("seed-{year}-{i}");
            let mut rec = PhotoRecord::new(&pid, "seed_post", PhotoStatus::Uploaded);
            rec.filename = Some(format!("u1-pseed_post-{pid}.jpg"));
            rec.media_key = Some(format!("mk-{pid}"));
            rec.dedup_key = Some(format!("dk-{pid}"));
            rec.taken_ts = Some(base_ts + f64::from(i));
            seeded.push(rec);
        }
    }
    ctx.db
        .photos
        .record_batch_sync(
            "u1",
            1,
            &["seed_post".to_owned()],
            &seeded,
            Some("Alb1"),
            &[PostRecord::new("seed_post")],
        )
        .unwrap();

    // Settle Alb1 first so its split failure is the one that surfaces.
    let alb1 = group.batches.remove(1);
    group.batches.insert(0, alb1);
    group.batches[0].results[0].cand.created_at =
        ArchiveTimestamp::from_unix_seconds(1_672_531_200);

    let (err, log_contents) = capture_group_log(dir.path(), || commit_prepared_group(&ctx, group));
    let err = err.unwrap_err();
    assert!(
        err.is_google_auth_expired(),
        "expected auth error, got {err}"
    );

    // The drift enqueued a durable repair job instead of executing inline.
    let job = ctx
        .db
        .repair_jobs
        .get_by_album_name("Alb1")
        .unwrap()
        .expect("drift must enqueue a repair job");
    assert_eq!(job.state, "pending");
    assert_eq!(job.reason, "layout_drift");
    // No shard album was created inline; the only create attempt is the attach path.
    let created = backend.created_with_keys.lock().unwrap().clone();
    assert!(
        created.iter().all(|(name, _)| name == "Alb1"),
        "inline split must not create shard albums; attempts: {created:?}"
    );

    // One shared Stage 2 commit fed every album's grouped settle; each album
    // warns once with only its own persisted keys, never the group-wide 12.
    let sizes = backend.commit_uploads_sizes.lock().unwrap().clone();
    assert_eq!(sizes.as_slice(), &[12]);
    assert_grouped_attach_pending_warnings(&ctx, &log_contents);
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
        }
    });
    post_batch.close(Duration::from_secs(2));
}
