//! Offline coverage for EXIF preservation and optional Google Photos metadata.

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tempfile::TempDir;
    use w2g_core::config::Settings;
    use w2g_core::config_profiles::MetadataMode;
    use w2g_core::models::{CaptionStatus, PhotoStatus};
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::{PendingPhoto, PostRecord, SyncDatabase, UploadCheckpoint, records::PhotoRecord};
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
    use w2g_media::exif_mutate::pin_jpeg_exif_time;
    use w2g_sync::error::SyncError;
    use w2g_sync::models::SyncStats;
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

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

    // A saved upload intent, not a fresh candidate, can reuse a key by hash.
    fn checkpoint_intent(
        db: &SyncDatabase,
        album_name: &str,
        uid: &str,
        pid: &str,
        post_id: &str,
        dedup_key: &str,
    ) {
        let mut photo = PhotoRecord::new(pid, post_id, PhotoStatus::Pending);
        photo.dedup_key = Some(dedup_key.to_owned());
        db.photos
            .checkpoint_uploads(&[UploadCheckpoint {
                album_name,
                uid,
                photo,
            }])
            .unwrap();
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
        checkpoint_intent(&db, "Reuse", "200", "reuse", "reuse", &reused_key);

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

    #[test]
    fn watch_late_photo_curates_new_and_reused_media_like_ordinary() {
        for reuse in [false, true] {
            let dir = TempDir::new().unwrap();
            let uid = "100";
            let album = "Watch album";
            let (mut settings, db) =
                temp_settings_and_db(dir.path(), vec![(album.to_owned(), vec![uid.to_owned()])]);
            settings.metadata_mode = MetadataMode::Curate;
            settings.safety.trash_displaced_duplicates = true;
            settings.favorites.best_photos = true;
            settings.favorites.min_score = 0.0;
            db.albums
                .upsert_album_preserving_metadata(None, album, None, vec![uid.to_owned()])
                .unwrap();
            bind_test_destinations(&settings, &db);
            let album_id = db.albums.get_album_id(album).unwrap().unwrap();

            let jpeg = camera_jpeg(9);
            seed_late_metadata_fixture(&db, uid, album, &jpeg);
            let hash = calculate_sha1_hash(&pin_jpeg_exif_time(&jpeg)).0;
            let backend = Arc::new(MockRpcBackend::default());
            if reuse {
                checkpoint_intent(
                    &db,
                    album,
                    uid,
                    "late",
                    "123456",
                    &sha1_bytes_to_dedup_key(&hash),
                );
                backend
                    .existing_by_hash
                    .lock()
                    .unwrap()
                    .insert(hash.clone(), "existing-media".to_owned());
            } else {
                *backend.fixed_media_key.lock().unwrap() = Some("fresh-media".to_owned());
            }
            let media_key = if reuse {
                "existing-media"
            } else {
                "fresh-media"
            };
            let media = Arc::new(MockMedia::default());
            media.originals.lock().unwrap().insert(
                "https://wx1.sinaimg.cn/large/late.jpg".to_owned(),
                Ok(Some(jpeg)),
            );

            assert_eq!(run(&settings, &db, &media, &backend).unwrap().uploaded, 1);
            assert_eq!(
                backend.added_to_album.lock().unwrap().as_slice(),
                &[(album_id, vec![media_key.to_owned()])],
            );
            let late = db.query_photo_detail(uid, "late").unwrap().unwrap();
            assert_eq!(late.item.status, "uploaded");
            assert_eq!(late.media_key.as_deref(), Some(media_key));
            assert_eq!(late.post_content.as_deref(), Some("Original post caption"));
            let old = db.query_photo_detail(uid, "first").unwrap().unwrap();
            assert_eq!(old.item.status, "uploaded");
            assert_eq!(old.media_key.as_deref(), Some("original-media"));
            assert_eq!(old.dedup_key.as_deref(), Some("original-dedup"));
            assert_eq!(old.item.caption_status, "applied");
            assert_eq!(old.item.is_favorite, 1);
            // First-run curation (not just second-run backlog repair) applies.
            assert_late_curated(&db, &backend, uid, &hash);

            assert_eq!(run(&settings, &db, &media, &backend).unwrap().uploaded, 0);
            assert_late_metadata_backlog_empty(&db);
            assert_late_curated(&db, &backend, uid, &hash);
            let commits = backend.committed_items.lock().unwrap();
            assert_eq!(commits.len(), usize::from(!reuse));
            if !reuse {
                assert_eq!(
                    commits[0].1, None,
                    "verify returned identity before curation"
                );
            }
            assert!(backend.trashed_keys.lock().unwrap().is_empty());
            assert!(backend.reordered_albums.lock().unwrap().is_empty());
            assert!(db.repair_jobs.get_by_album_name(album).unwrap().is_none());
        }
    }

    fn assert_late_curated(db: &SyncDatabase, backend: &MockRpcBackend, uid: &str, hash: &[u8]) {
        let late_key = sha1_bytes_to_dedup_key(hash);
        let late = db.query_photo_detail(uid, "late").unwrap().unwrap();
        assert_eq!(late.item.caption_status, "applied");
        assert_eq!(late.item.is_favorite, 1);
        let captioned = backend.captioned_items.lock().unwrap();
        assert!(
            captioned
                .iter()
                .any(|(key, caption)| *key == late_key && caption.contains("Original post caption")),
            "late photo must receive a post-batch caption: {captioned:?}"
        );
        drop(captioned);
        assert!(
            backend
                .favorited_keys
                .lock()
                .unwrap()
                .iter()
                .any(|(key, yes)| *key == late_key && *yes)
        );
    }

    fn assert_late_metadata_backlog_empty(db: &SyncDatabase) {
        assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 0);
        assert_eq!(
            db.metadata
                .get_favorite_candidates(0.0, None, None)
                .unwrap(),
            Vec::<w2g_db::FavoritePhotoRow>::new(),
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            Vec::<(String, String, String)>::new(),
        );
    }

    fn seed_late_metadata_fixture(db: &SyncDatabase, uid: &str, album: &str, jpeg: &[u8]) {
        let now = 1_800_000_000;
        let post_id = "123456";
        let mut post = PostRecord::new(post_id);
        post.content = Some("Original post caption".to_owned());
        post.posted_ts = Some(1_799_999_990.0);
        let first = PendingPhoto::new("first", post_id, None, 1, 1);
        assert_eq!(
            db.discovery
                .add_watch_discovery(uid, &post, &[first], now)
                .unwrap(),
            Some(1)
        );

        let old_phash = !w2g_media::phash::compute_phash_from_bytes(jpeg).unwrap();
        let mut old = make_uploaded_record(
            "first",
            post_id,
            "original-media",
            "original-dedup",
            Some(old_phash),
            None,
        );
        old.caption_status = CaptionStatus::Applied;
        db.photos
            .record_batch_sync(uid, 1, &[post_id], &[old], Some(album), &[])
            .unwrap();
        db.metadata.set_photo_favorite(uid, "first", true).unwrap();

        let due = now + 30 * 60;
        let tickets = db
            .read_view()
            .due_watch_rechecks(&std::collections::HashSet::from([uid.to_owned()]), due, 1)
            .unwrap();
        assert_eq!(tickets.len(), 1);
        let claim = db
            .discovery
            .claim_watch_recheck(&tickets[0], due)
            .unwrap()
            .unwrap();
        let late = PendingPhoto::new("late", post_id, None, 2, 2);
        assert_eq!(
            db.discovery
                .commit_watch_recheck(&claim, &[late], due, None)
                .unwrap(),
            1
        );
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
        checkpoint_intent(db, "Selected", "200", "reuse", "reuse", &key);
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
        if partial_preflight {
            exercise_partial_preflight(&full, &db, &media, &backend);
            return;
        }
        let mut scoped = full.clone();
        scoped.scoped = true;
        scoped.albums.retain(|(album, _)| album == "Selected");
        assert_eq!(run(&scoped, &db, &media, &backend).unwrap().uploaded, 2);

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

    fn exercise_partial_preflight(
        full: &Settings,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
    ) {
        let id = db.albums.get_album_id("Outside").unwrap().unwrap();
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert(id.clone());
        let error = run(full, db, media, backend).unwrap_err();
        assert!(error.to_string().contains("Outside"), "{error}");
        assert!(backend.checked_album_ids.lock().unwrap().contains(&id));
        let reuse = db.query_photo_detail("200", "reuse").unwrap().unwrap();
        assert_eq!(reuse.item.status, "uploaded");
        assert_eq!(reuse.item.caption_status, CaptionStatus::Pending.as_str());
        assert_eq!(reuse.item.is_favorite, 0);
        let fresh = db.query_photo_detail("200", "fresh").unwrap().unwrap();
        assert_eq!(fresh.item.caption_status, CaptionStatus::Applied.as_str());
        assert_eq!(fresh.item.is_favorite, 1);
        let key = fresh.dedup_key.unwrap();
        let captions = backend.captioned_items.lock().unwrap().clone();
        assert_eq!(captions.len(), 1);
        assert_eq!(captions[0].0, key);
        assert_eq!(*backend.favorited_keys.lock().unwrap(), vec![(key, true)]);
        let commits = backend.committed_items.lock().unwrap().clone();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].1, None);
        assert_full_run_resumes_shared_metadata(
            full,
            db,
            media,
            backend,
            &reuse.dedup_key.unwrap(),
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
    fn commit_cannot_caption_an_unverified_media_alias_before_attachment() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("Outside".to_owned(), vec!["100".to_owned()]),
                ("Selected".to_owned(), vec!["200".to_owned()]),
            ],
        );
        settings.metadata_mode = MetadataMode::Curate;
        settings.favorites.min_score = 0.0;
        for (name, uids) in &settings.albums {
            db.albums.ensure_runtime_album_for_uids(name, uids).unwrap();
        }
        bind_test_destinations(&settings, &db);
        let mut post = PostRecord::new("before");
        post.content = Some("Existing caption".to_owned());
        let existing =
            make_uploaded_record("old", "before", "aliased-media", "old-dedup", None, None);
        db.photos
            .record_batch_sync("100", 1, &["before"], &[existing], Some("Outside"), &[post])
            .unwrap();
        let backend = Arc::new(MockRpcBackend::default());
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert(db.albums.get_album_id("Outside").unwrap().unwrap());
        *backend.fixed_media_key.lock().unwrap() = Some("aliased-media".to_owned());
        let media = Arc::new(MockMedia::default());
        queue_fixture(&db, &media, "200", "new", camera_jpeg(17));

        let error = run(&settings, &db, &media, &backend).unwrap_err();
        assert!(error.to_string().contains("Outside"), "{error}");
        let detail = db.query_photo_detail("200", "new").unwrap().unwrap();
        assert_eq!(detail.item.status, "uploaded");
        assert_eq!(detail.media_key.as_deref(), Some("aliased-media"));
        assert_ne!(detail.dedup_key.as_deref(), Some("old-dedup"));
        assert_eq!(detail.item.caption_status, CaptionStatus::Pending.as_str());
        assert_eq!(detail.item.is_favorite, 0);
        let commits = backend.committed_items.lock().unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].1, None);
        assert_eq!(
            *backend.captioned_items.lock().unwrap(),
            Vec::<(String, String)>::new()
        );
        assert_eq!(
            *backend.favorited_keys.lock().unwrap(),
            Vec::<(String, bool)>::new()
        );
    }

    #[test]
    fn explicit_scope_defers_new_metadata_without_losing_shared_backlog() {
        exercise_scoped_curation(false);
    }

    #[test]
    fn inaccessible_destination_does_not_defer_healthy_metadata() {
        exercise_scoped_curation(true);
    }
}
