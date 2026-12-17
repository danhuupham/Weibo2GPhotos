//! Offline coverage for EXIF preservation and optional Google Photos metadata.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tempfile::TempDir;
    use w2g_core::config::Settings;
    use w2g_core::config_profiles::MetadataMode;
    use w2g_core::models::CaptionStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::{PendingPhoto, PostRecord, SyncDatabase};
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
    use w2g_media::exif_mutate::pin_jpeg_exif_time;
    use w2g_sync::error::SyncError;
    use w2g_sync::models::SyncStats;
    use w2g_sync::sync_run::{
        SyncDeps, SyncRunOptions, run_sync_with_deps_options, should_force_upload,
    };

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockRpcBackend, MockWeibo, bind_test_destinations,
        make_patterned_jpeg, make_uploaded_record, temp_settings_and_db,
    };

    fn camera_jpeg(seed: u8) -> Vec<u8> {
        let jpeg = make_patterned_jpeg(320, 320, seed);
        let capture_date = b"2001:02:03 04:05:06\0";
        // One TIFF DateTime ASCII field, pointing to data after the first IFD.
        let payload = [
            b"Exif\0\0II\x2a\x00\x08\x00\x00\x00\x01\x00\x32\x01\x02\x00".as_slice(),
            b"\x14\x00\x00\x00\x1a\x00\x00\x00\x00\x00\x00\x00",
            capture_date,
        ]
        .concat();
        let len = u16::try_from(payload.len() + 2).unwrap().to_be_bytes();
        [&jpeg[..2], b"\xff\xe1", &len, &payload, &jpeg[2..]].concat()
    }

    fn queue_fixture(db: &SyncDatabase, media: &MockMedia, uid: &str, id: &str, jpeg: Vec<u8>) {
        let mut post = PostRecord::new(id);
        post.content = Some("Fixture source caption".to_owned());
        db.discovery
            .record_discovery_page(
                uid,
                &[id.to_owned()],
                &[PendingPhoto::new(id, id, None, 1, 1)],
                None,
                true,
                &[post],
            )
            .unwrap();
        media.originals.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/large/{id}.jpg"),
            Ok(Some(jpeg)),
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
            should_force_upload(settings),
            SyncRunOptions {
                skip_discovery: true,
                ..Default::default()
            },
        )
    }

    #[test]
    fn preserve_keeps_camera_bytes_and_does_not_edit_shared_or_new_remote_metadata() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            [("Older", "100"), ("Reuse", "200"), ("Fresh", "300")]
                .into_iter()
                .map(|(album, uid)| (album.to_owned(), vec![uid.to_owned()]))
                .collect(),
        );
        settings.metadata_mode = MetadataMode::Preserve;
        settings.safety.check_remote_duplicates = true;
        settings.favorites.min_score = 0.0;
        for (album, uids) in &settings.albums {
            db.albums
                .ensure_runtime_album_for_uids(album, uids)
                .unwrap();
        }

        bind_test_destinations(&settings, &db);

        let backend = Arc::new(MockRpcBackend::default());
        let media = Arc::new(MockMedia::default());
        let reused = camera_jpeg(9);
        let reused_hash = calculate_sha1_hash(&reused).0;
        let reused_key = sha1_bytes_to_dedup_key(&reused_hash);
        let old = make_uploaded_record("old", "old_post", "fixture-key", &reused_key, None, None);
        let mut old_post = PostRecord::new("old_post");
        old_post.content = Some("Unsent older caption".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["old_post".to_owned()],
                &[old],
                Some("Older"),
                &[old_post],
            )
            .unwrap();
        backend
            .existing_by_hash
            .lock()
            .unwrap()
            .insert(reused_hash, "fixture-key".to_owned());
        queue_fixture(&db, &media, "200", "reuse", reused);

        let fresh = camera_jpeg(17);
        assert_ne!(pin_jpeg_exif_time(&fresh), fresh);
        let fresh_key = sha1_bytes_to_dedup_key(&calculate_sha1_hash(&fresh).0);
        queue_fixture(&db, &media, "300", "fresh", fresh);

        run(&settings, &db, &media, &backend).unwrap();

        for (uid, pid, key) in [
            ("100", "old", reused_key.as_str()),
            ("200", "reuse", reused_key.as_str()),
            ("300", "fresh", fresh_key.as_str()),
        ] {
            let item = db.query_photo_detail(uid, pid).unwrap().unwrap();
            assert_eq!(item.item.status, "uploaded");
            assert_eq!(item.item.caption_status, CaptionStatus::Pending.as_str());
            assert_eq!(item.item.is_favorite, 0);
            assert_eq!(item.dedup_key.as_deref(), Some(key));
            assert!(item.post_content.is_some());
        }

        let commits = backend.committed_items.lock().unwrap();
        assert_eq!(
            commits.len(),
            1,
            "reused item should not be committed again"
        );
        assert!(
            commits[0].1.is_none(),
            "no inline caption on the fresh upload"
        );
        assert!(backend.captioned_items.lock().unwrap().is_empty());
        assert!(backend.favorited_keys.lock().unwrap().is_empty());
        assert!(backend.trashed_keys.lock().unwrap().is_empty());
    }

    fn seed_scoped_reuse(db: &SyncDatabase, media: &MockMedia, backend: &MockRpcBackend) -> String {
        let image = camera_jpeg(9);
        let hash = calculate_sha1_hash(&pin_jpeg_exif_time(&image)).0;
        let key = sha1_bytes_to_dedup_key(&hash);
        let old = make_uploaded_record("old", "old_post", "fixture-key", &key, None, None);
        let mut post = PostRecord::new("old_post");
        post.content = Some("Outside album caption".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["old_post".to_owned()],
                &[old],
                Some("Outside"),
                &[post],
            )
            .unwrap();
        backend
            .existing_by_hash
            .lock()
            .unwrap()
            .insert(hash, "fixture-key".to_owned());
        queue_fixture(db, media, "200", "reuse", image);
        queue_fixture(db, media, "200", "fresh", camera_jpeg(17));
        key
    }

    fn exercise_scoped_curation(partial_preflight: bool) {
        let dir = TempDir::new().unwrap();
        let (mut full, db) = temp_settings_and_db(
            dir.path(),
            [("Outside", "100"), ("Selected", "200")]
                .into_iter()
                .map(|(album, uid)| (album.to_owned(), vec![uid.to_owned()]))
                .collect(),
        );
        full.metadata_mode = MetadataMode::Curate;
        full.safety.check_remote_duplicates = true;
        full.favorites.min_score = 0.0;
        for (album, uids) in &full.albums {
            db.albums
                .ensure_runtime_album_for_uids(album, uids)
                .unwrap();
        }
        bind_test_destinations(&full, &db);
        let backend = Arc::new(MockRpcBackend::default());
        let media = Arc::new(MockMedia::default());
        let shared_key = seed_scoped_reuse(&db, &media, &backend);
        let mut scoped = full.clone();
        if partial_preflight {
            let id = db.albums.get_album_id("Outside").unwrap().unwrap();
            backend.inaccessible_album_ids.lock().unwrap().insert(id);
            let err = run(&scoped, &db, &media, &backend).unwrap_err();
            assert!(err.to_string().contains("Outside"), "{err}");
        } else {
            scoped.scoped = true;
            scoped.albums.retain(|(album, _)| album == "Selected");
            assert_eq!(run(&scoped, &db, &media, &backend).unwrap().uploaded, 2);
        }

        let reuse = db.query_photo_detail("200", "reuse").unwrap().unwrap();
        assert_eq!(reuse.item.status, "uploaded");
        assert_eq!(reuse.media_key.as_deref(), Some("fixture-key"));
        assert_eq!(reuse.item.caption_status, CaptionStatus::Pending.as_str());
        assert_eq!(reuse.item.is_favorite, 0);
        let fresh = db.query_photo_detail("200", "fresh").unwrap().unwrap();
        assert_eq!(fresh.item.status, "uploaded");
        assert_eq!(fresh.item.caption_status, CaptionStatus::Pending.as_str());
        assert_eq!(fresh.item.is_favorite, 0);
        let fresh_key =
            sha1_bytes_to_dedup_key(&calculate_sha1_hash(&pin_jpeg_exif_time(&camera_jpeg(17))).0);
        assert_eq!(fresh.dedup_key.as_deref(), Some(fresh_key.as_str()));
        let commits = backend.committed_items.lock().unwrap().clone();
        assert_eq!(commits.len(), 1, "reuse needs attachment, not upload");
        assert_eq!(commits[0].1, None, "scoped commits omit inline captions");
        assert!(backend.captioned_items.lock().unwrap().is_empty());
        assert!(backend.favorited_keys.lock().unwrap().is_empty());

        // A subsequent scoped sync can edit the fresh item, but not the one shared
        // with Outside. Then a full run can pick up that still-pending metadata.
        let mut selected_only = full.clone();
        selected_only.scoped = true;
        selected_only
            .albums
            .retain(|(album, _)| album == "Selected");
        run(&selected_only, &db, &media, &backend).unwrap();
        let captions = backend.captioned_items.lock().unwrap().clone();
        let favorites = backend.favorited_keys.lock().unwrap().clone();
        assert_eq!(captions.len(), 1);
        assert_eq!(captions[0].0, fresh_key);
        assert_eq!(favorites, vec![(fresh_key, true)]);
        let reuse = db.query_photo_detail("200", "reuse").unwrap().unwrap();
        assert_eq!(reuse.item.caption_status, CaptionStatus::Pending.as_str());
        assert_eq!(reuse.item.is_favorite, 0);

        assert_full_run_resumes_shared_metadata(
            &full,
            &db,
            &media,
            &backend,
            &shared_key,
            &commits,
        );
    }

    fn assert_full_run_resumes_shared_metadata(
        full: &Settings,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
        shared_key: &str,
        commits: &[(String, Option<String>)],
    ) {
        backend.inaccessible_album_ids.lock().unwrap().clear();
        assert_eq!(run(full, db, media, backend).unwrap().uploaded, 0);
        assert!(
            backend
                .captioned_items
                .lock()
                .unwrap()
                .iter()
                .any(|(key, _)| key == shared_key)
        );
        assert!(
            backend
                .favorited_keys
                .lock()
                .unwrap()
                .iter()
                .any(|(key, yes)| key == shared_key && *yes)
        );
        assert_eq!(backend.committed_items.lock().unwrap().as_slice(), commits);
    }

    #[test]
    fn explicit_scope_defers_new_metadata_without_losing_shared_backlog() {
        exercise_scoped_curation(false);
    }

    #[test]
    fn blocked_destination_also_defers_new_metadata_without_losing_shared_backlog() {
        exercise_scoped_curation(true);
    }
}
