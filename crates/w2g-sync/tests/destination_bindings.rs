//! Offline exact-ID preflight and durable attachment tests through the shared live entry point.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {

    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockRpcBackend, MockWeibo, make_patterned_jpeg,
        temp_settings_and_db,
    };
    use tempfile::TempDir;
    use w2g_core::config::Settings;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::SyncDatabase;
    use w2g_db::records::{PendingPhoto, PhotoRecord, PostRecord};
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
        run_sync_with_deps_options(
            settings,
            SyncDeps {
                db: Arc::clone(db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client: MockRpcBackend::client(Arc::clone(backend)),
                media: Arc::<MockMedia>::clone(media),
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                trigger_name: Some("watch"),
                skip_discovery: true,
                ..Default::default()
            },
        )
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
}
