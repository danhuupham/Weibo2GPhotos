//! Offline exact-ID preflight and durable attachment tests through the shared live entry point.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {

    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockRpcBackend, MockWeibo, make_patterned_jpeg,
        make_uploaded_record, temp_settings_and_db, test_settings_and_db_at,
    };
    use tempfile::TempDir;
    use w2g_core::config::Settings;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::SyncDatabase;
    use w2g_db::records::{PendingPhoto, PhotoRecord, PostRecord};
    use w2g_gphotos::error::RpcError;
    use w2g_sync::error::SyncError;
    use w2g_sync::models::SyncStats;
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

    fn seed_pending(db: &SyncDatabase, media: &MockMedia, uid: &str, pid: &str, seed: u8) {
        let post = format!("post_{pid}");
        let mut photo = PendingPhoto::new(pid, &post, None, 1, 1);
        photo.taken_ts = Some(1_766_000_000.0);
        db.discovery
            .record_discovery_page(
                uid,
                std::slice::from_ref(&post),
                &[photo],
                None,
                true,
                &[PostRecord::new(&post)],
            )
            .unwrap();
        let bytes = make_patterned_jpeg(160, 160, seed);
        media.previews.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
            bytes.clone(),
        );
        media.originals.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
            Ok(Some(bytes)),
        );
    }

    fn run(
        settings: &Settings,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
    ) -> Result<SyncStats, SyncError> {
        run_with_shutdown(
            settings,
            db,
            media,
            backend,
            Arc::new(GracefulShutdown::new()),
        )
        .0
    }

    fn run_with_shutdown(
        settings: &Settings,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
        shutdown: Arc<GracefulShutdown>,
    ) -> (Result<SyncStats, SyncError>, Option<i64>) {
        let activity = w2g_sync::progress::counters::RunActivity::new();
        let result = run_sync_with_deps_options(
            settings,
            SyncDeps {
                db: Arc::clone(db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client: MockRpcBackend::client(Arc::clone(backend)),
                media: Arc::<MockMedia>::clone(media),
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown,
                report_interval_secs: None,
                batch_progress: None,
                activity: Some(activity.clone()),
            },
            None,
            true,
            SyncRunOptions {
                trigger_name: Some("watch"),
                skip_discovery: true,
                ..Default::default()
            },
        );
        (result, activity.snapshot().run_id)
    }

    fn bind_all_albums(db: &SyncDatabase, settings: &Settings) {
        for (album, uids) in &settings.albums {
            db.albums
                .upsert_album_preserving_metadata(None, album, None, uids.clone())
                .unwrap();
            db.albums
                .set_album_id(album, &format!("dest-{album}"))
                .unwrap();
        }
    }

    fn checked_ids(backend: &MockRpcBackend) -> Vec<String> {
        let mut ids = backend.checked_album_ids.lock().unwrap().clone();
        ids.sort();
        ids.dedup();
        ids
    }

    fn checked_count(backend: &MockRpcBackend) -> usize {
        backend.checked_album_ids.lock().unwrap().len()
    }

    #[test]
    fn another_profiles_saved_destination_blocks_the_upload_locally() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Selected".to_owned(), vec!["100".to_owned()])],
        );
        // Two pre-existing saved bindings must fail closed even when only one is selected.
        db.albums
            .set_album_id("Selected", "shared-destination")
            .unwrap();
        db.albums
            .set_album_id("Other", "shared-destination")
            .unwrap();
        let media = Arc::new(MockMedia::default());
        seed_pending(&db, &media, "100", "candidate", 19);
        let backend = Arc::new(MockRpcBackend::default());
        let err = run(&settings, &db, &media, &backend).unwrap_err();
        assert!(
            matches!(err, SyncError::InvalidInput(ref reason) if reason.contains("ambiguous") && reason.contains("\"Selected\"")),
            "{err}"
        );
        assert_eq!(checked_ids(&backend), Vec::<String>::new());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
    }

    #[test]
    fn blocked_binding_never_stages_for_that_album_and_a_peer_still_uploads() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            [
                ("Ready", "ready"),
                ("Unbound", "unbound"),
                ("Stale", "stale"),
                ("Shard", "shard"),
            ]
            .into_iter()
            .map(|(name, uid)| (name.to_owned(), vec![uid.to_owned()]))
            .collect(),
        );
        for (album, uids) in &settings.albums {
            db.albums
                .ensure_runtime_album_for_uids(album, uids)
                .unwrap();
        }
        db.albums.set_album_id("Ready", "ready_id").unwrap();
        db.albums.set_album_id("Stale", "stale_id").unwrap();
        db.albums.set_album_id("Shard", "shard_primary_id").unwrap();
        db.albums
            .upsert_album_shard("Shard", 2020, 2022, "unreadable_shard_id", false)
            .unwrap();

        let media = Arc::new(MockMedia::default());
        for (uid, pid, seed) in [
            ("ready", "ready_pic", 13),
            ("unbound", "unbound_pic", 30),
            ("stale", "stale_pic", 85),
            ("stale", "pending_pic", 106),
            ("shard", "shard_pic", 149),
        ] {
            seed_pending(&db, &media, uid, pid, seed);
        }
        let mut committed =
            PhotoRecord::new("pending_pic", "post_pending_pic", PhotoStatus::Pending);
        committed.media_key = Some("checkpoint_media_key".to_owned());
        committed.dedup_key = Some("checkpoint_dedup_key".to_owned());
        committed.last_error = Some("attach-pending".to_owned());
        db.photos
            .record_batch_sync(
                "stale",
                1,
                &["post_pending_pic".to_owned()],
                &[committed],
                Some("Stale"),
                &[PostRecord::new("post_pending_pic")],
            )
            .unwrap();

        let backend = Arc::new(MockRpcBackend::default());
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .extend(["stale_id".to_owned(), "unreadable_shard_id".to_owned()]);
        let err = run(&settings, &db, &media, &backend)
            .unwrap_err()
            .to_string();
        for name in ["Unbound", "Stale", "Shard"] {
            assert!(err.contains(name), "{err}");
        }
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        assert!(backend.created_albums.lock().unwrap().is_empty());
        let added = backend.added_to_album.lock().unwrap().clone();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].0, "ready_id");
        assert_eq!(
            db.albums.get_album_id("Stale").unwrap().as_deref(),
            Some("stale_id")
        );
        assert_eq!(db.albums.get_album_id("Unbound").unwrap(), None);
        assert_eq!(
            db.albums.get_album_shards("Shard").unwrap()[0].album_id,
            "unreadable_shard_id"
        );
        let checkpoint = db
            .query_photo_detail("stale", "pending_pic")
            .unwrap()
            .unwrap();
        assert_eq!(checkpoint.item.status, "pending");
        assert_eq!(checkpoint.item.attempts, 0);
        assert_eq!(
            checkpoint.media_key.as_deref(),
            Some("checkpoint_media_key")
        );

        // Model an explicit replacement of the one stale primary binding. Nothing is reuploaded
        // for the previous checkpoint; only the other (never-staged) photo needs an upload.
        db.albums.set_album_id("Stale", "replacement_id").unwrap();
        settings.albums.retain(|(name, _)| name == "Stale");
        let retry = Arc::new(MockRpcBackend::default());
        let stats = run(&settings, &db, &media, &retry).unwrap();
        assert_eq!(stats.uploaded, 2);
        assert_eq!(retry.stage_upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(retry.committed_items.lock().unwrap().len(), 1);
        assert!(retry.created_albums.lock().unwrap().is_empty());
        assert!(
            retry
                .added_to_album
                .lock()
                .unwrap()
                .iter()
                .any(|(id, keys)| {
                    id == "replacement_id" && keys.iter().any(|key| key == "checkpoint_media_key")
                })
        );
    }

    #[test]
    fn apply_with_no_verified_destinations_makes_no_remote_mutations() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Unbound".to_owned(), vec!["test_uid".to_owned()])],
        );
        let media = Arc::new(MockMedia::default());
        seed_pending(&db, &media, "test_uid", "only_pic", 11);
        let backend = Arc::new(MockRpcBackend::default());
        let err = run(&settings, &db, &media, &backend).unwrap_err();
        assert!(err.to_string().contains("Run album bind"));
        assert!(backend.checked_album_ids.lock().unwrap().is_empty());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.committed_items.lock().unwrap().is_empty());
        assert!(backend.created_albums.lock().unwrap().is_empty());
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.captioned_items.lock().unwrap().is_empty());
        assert!(backend.trashed_keys.lock().unwrap().is_empty());
        assert_eq!(
            db.discovery.count_pending_photos(Some("test_uid")).unwrap(),
            1
        );
    }

    #[test]
    fn a_local_block_does_not_disable_metadata_repair_for_healthy_albums() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("Healthy".to_owned(), vec!["healthy_uid".to_owned()]),
                ("Unbound".to_owned(), vec!["unbound_uid".to_owned()]),
            ],
        );
        for (album, uids) in &settings.albums {
            db.albums
                .upsert_album_preserving_metadata(None, album, None, uids.clone())
                .unwrap();
        }
        db.albums.set_album_id("Healthy", "healthy_id").unwrap();

        let mut post = PostRecord::new("healthy_post");
        post.content = Some("Healthy caption body".to_owned());
        let mut photo = PhotoRecord::new("healthy_p", "healthy_post", PhotoStatus::Uploaded);
        photo.dedup_key = Some("DK_HEALTHY".to_owned());
        photo.media_key = Some("MK_HEALTHY".to_owned());
        photo.filename = Some("uhealthy-phealthy_post-i01.jpg".to_owned());
        db.photos
            .record_batch_sync(
                "healthy_uid",
                1,
                &["healthy_post".to_owned()],
                &[photo],
                Some("Healthy"),
                &[post],
            )
            .unwrap();

        let media = Arc::new(MockMedia::default());
        let backend = Arc::new(MockRpcBackend::default());
        let err = run(&settings, &db, &media, &backend).unwrap_err();

        assert!(err.to_string().contains("Unbound"), "{err}");
        assert!(
            backend
                .captioned_items
                .lock()
                .unwrap()
                .iter()
                .any(|(key, _)| key == "DK_HEALTHY"),
            "healthy album metadata repair must still run"
        );
    }

    #[test]
    fn maintenance_only_block_is_reported_without_losing_work_or_blocking_healthy_peers() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("Healthy".to_owned(), vec!["100".to_owned()]),
                ("Missing".to_owned(), vec!["200".to_owned()]),
            ],
        );
        bind_all_albums(&db, &settings);
        for (uid, album, pid, key) in [
            ("100", "Healthy", "p1", "dk1"),
            ("200", "Missing", "p2", "dk2"),
        ] {
            let post_id = format!("post_{pid}");
            let mut post = PostRecord::new(&post_id);
            post.content = Some(format!("Caption for {pid}"));
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    std::slice::from_ref(&post_id),
                    &[make_uploaded_record(pid, &post_id, pid, key, None, None)],
                    Some(album),
                    &[post],
                )
                .unwrap();
        }
        let backend = Arc::new(MockRpcBackend::default());
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert("dest-Missing".to_owned());
        let media = Arc::new(MockMedia::default());
        let err = run(&settings, &db, &media, &backend).unwrap_err();
        assert!(err.to_string().contains("Missing"), "{err}");
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        let sent: Vec<_> = backend
            .captioned_items
            .lock()
            .unwrap()
            .iter()
            .map(|(key, _)| key.clone())
            .collect();
        assert_eq!(sent, ["dk1"]);
        assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 1);

        backend.inaccessible_album_ids.lock().unwrap().clear();
        run(&settings, &db, &media, &backend).unwrap();
        let sent: Vec<_> = backend
            .captioned_items
            .lock()
            .unwrap()
            .iter()
            .map(|(key, _)| key.clone())
            .collect();
        assert_eq!(sent, ["dk1", "dk2"]);
        assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 0);
    }

    fn large_bound_roster(dir: &Path, prefix: &str) -> (Settings, Arc<SyncDatabase>) {
        let albums = (0..500)
            .map(|i| (format!("{prefix} {i}"), vec![format!("uid{i}")]))
            .collect();
        // These tests measure provider calls, not filesystem durability. Keep real
        // transactions and the full roster without forcing 1,000 fixture commits to disk.
        let (settings, db) = test_settings_and_db_at(dir, Path::new(":memory:"), albums);
        bind_all_albums(&db, &settings);
        (settings, db)
    }

    #[test]
    fn idle_albums_make_no_destination_verification_requests() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = large_bound_roster(dir.path(), "Idle");
        let media = Arc::new(MockMedia::default());
        let backend = Arc::new(MockRpcBackend::default());

        let stats = run(&settings, &db, &media, &backend).unwrap();

        assert_eq!(stats.uploaded, 0);
        assert_eq!(checked_ids(&backend), Vec::<String>::new());
    }

    #[test]
    fn only_albums_with_work_verify_their_destinations() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = large_bound_roster(dir.path(), "Album");
        let media = Arc::new(MockMedia::default());
        for i in 0..5 {
            seed_pending(
                &db,
                &media,
                &format!("uid{i}"),
                &format!("pic{i}"),
                (i + 1) as u8,
            );
        }
        let backend = Arc::new(MockRpcBackend::default());

        let stats = run(&settings, &db, &media, &backend).unwrap();

        assert_eq!(stats.uploaded, 5);
        assert_eq!(
            checked_ids(&backend),
            (0..5)
                .map(|i| format!("dest-Album {i}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(checked_count(&backend), 5);
    }

    #[test]
    fn repeated_chunks_reuse_one_primary_and_shard_verification() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Sharded".to_owned(), vec!["sharded_uid".to_owned()])],
        );
        settings.photos_per_batch = 1;
        db.albums
            .ensure_runtime_album_for_uids("Sharded", &["sharded_uid".to_owned()])
            .unwrap();
        db.albums.set_album_id("Sharded", "primary_id").unwrap();
        db.albums
            .upsert_album_shard("Sharded", 2020, 2022, "shard_id", false)
            .unwrap();
        let media = Arc::new(MockMedia::default());
        for i in 0..5 {
            seed_pending(
                &db,
                &media,
                "sharded_uid",
                &format!("shard_pic{i}"),
                (i + 20) as u8,
            );
        }
        let backend = Arc::new(MockRpcBackend::default());

        let stats = run(&settings, &db, &media, &backend).unwrap();

        assert_eq!(stats.uploaded, 5);
        assert_eq!(checked_ids(&backend), vec!["primary_id", "shard_id"]);
        assert_eq!(checked_count(&backend), 2);
    }

    #[test]
    fn staging_retries_transient_errors_but_stops_on_auth_expiry() {
        let transient = || RpcError::Transport {
            message: "mock transport unavailable".to_owned(),
            is_timeout: true,
            url: None,
        };
        let expired = || RpcError::GoogleAuthExpired {
            message: "mock authorization expired".to_owned(),
            status_code: Some(401),
        };
        for (failures, expected_calls, should_upload) in [
            (vec![expired()], 1, false),
            (vec![transient(), expired()], 2, false),
            (vec![transient()], 2, true),
        ] {
            let dir = TempDir::new().unwrap();
            let (settings, db) = temp_settings_and_db(
                dir.path(),
                vec![("Stage".to_owned(), vec!["100".to_owned()])],
            );
            bind_all_albums(&db, &settings);
            let media = Arc::new(MockMedia::default());
            seed_pending(&db, &media, "100", "candidate", 23);
            let backend = Arc::new(MockRpcBackend::default());
            backend
                .upload_results
                .lock()
                .unwrap()
                .extend(failures.into_iter().map(Err));
            let result = run(&settings, &db, &media, &backend);
            let photo = db.query_photo_detail("100", "candidate").unwrap().unwrap();
            assert_eq!(
                backend.stage_upload_calls.load(Ordering::SeqCst),
                expected_calls
            );
            if should_upload {
                assert_eq!(result.unwrap().uploaded, 1);
                assert_eq!(photo.item.status, "uploaded");
            } else {
                assert!(result.unwrap_err().is_google_auth_expired());
                assert!(backend.committed_items.lock().unwrap().is_empty());
                assert!(backend.added_to_album.lock().unwrap().is_empty());
                assert_eq!(photo.item.status, "pending");
                assert_eq!(photo.item.attempts, 0);
            }
        }
    }

    #[test]
    fn destination_auth_expiry_aborts_the_run_before_staging() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Expired".to_owned(), vec!["expired_uid".to_owned()])],
        );
        bind_all_albums(&db, &settings);
        let media = Arc::new(MockMedia::default());
        seed_pending(&db, &media, "expired_uid", "expired_pic", 63);
        let backend = Arc::new(MockRpcBackend::default());
        *backend.collection_error.lock().unwrap() = Some(RpcError::GoogleAuthExpired {
            message: "expired during destination check".to_owned(),
            status_code: Some(401),
        });

        let (result, run_id) = run_with_shutdown(
            &settings,
            &db,
            &media,
            &backend,
            Arc::new(GracefulShutdown::new()),
        );
        let err = result.unwrap_err();
        assert!(err.is_google_auth_expired(), "{err}");
        assert_eq!(run_id, Some(db.runs.get_recent_runs(1).unwrap()[0].run_id));
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        let detail = db
            .query_photo_detail("expired_uid", "expired_pic")
            .unwrap()
            .unwrap();
        assert_eq!(detail.item.attempts, 0);
    }

    #[test]
    fn dry_run_makes_no_destination_verification_requests() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Unbound".to_owned(), vec!["dry_uid".to_owned()])],
        );
        settings.dry_run = true;
        let media = Arc::new(MockMedia::default());
        seed_pending(&db, &media, "dry_uid", "dry_pic", 41);
        let backend = Arc::new(MockRpcBackend::default());

        let (result, run_id) = run_with_shutdown(
            &settings,
            &db,
            &media,
            &backend,
            Arc::new(GracefulShutdown::new()),
        );
        result.unwrap();
        assert_eq!(run_id, None);
        assert_eq!(checked_ids(&backend), Vec::<String>::new());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stopped_run_leaves_pending_work_untouched() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Stopped".to_owned(), vec!["stopped_uid".to_owned()])],
        );
        bind_all_albums(&db, &settings);
        let media = Arc::new(MockMedia::default());
        seed_pending(&db, &media, "stopped_uid", "stopped_pic", 57);
        let backend = Arc::new(MockRpcBackend::default());
        let shutdown = Arc::new(GracefulShutdown::new());
        shutdown.stop_event.set();

        let (result, _) = run_with_shutdown(&settings, &db, &media, &backend, shutdown);
        assert!(matches!(result, Err(SyncError::Interrupted(_))));

        assert_eq!(checked_ids(&backend), Vec::<String>::new());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        let detail = db
            .query_photo_detail("stopped_uid", "stopped_pic")
            .unwrap()
            .unwrap();
        assert_eq!(detail.item.status, "pending");
        assert_eq!(detail.item.attempts, 0);
        assert_eq!(
            db.discovery
                .count_pending_photos(Some("stopped_uid"))
                .unwrap(),
            1
        );
    }
}
