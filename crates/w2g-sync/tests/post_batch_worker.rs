//! Offline tests for `PostBatchWorker` metadata/trash pools.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::models::{FavoritePhotoRow, PhotoStatus};
    use w2g_core::shutdown::{GracefulShutdown, StopEvent};
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::metadata::tasks::MetadataEntry;
    use w2g_gphotos::rpc::client::{GPhotosClient, RpcBackend};
    use w2g_gphotos::rpc::gate::PriorityGuard;
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_sync::commit::caption_format::CaptionEntry;
    use w2g_sync::dedup::retire::TrashTarget;
    use w2g_sync::post_batch::{PostBatchWorker, StartupMetadataBacklog};
    use w2g_sync::scheduler::abort::RunAbort;

    use crate::support::{MockMobileBackend, make_uploaded_record, temp_settings_and_db};

    #[test]
    fn post_batch_drains_startup_backlog_and_records_auth_expiration_on_trash() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        db.albums
            .upsert_album_preserving_metadata(None, "Alb", None, vec!["100".to_owned()])
            .unwrap();
        db.albums.set_album_id("Alb", "alb_destination").unwrap();

        let mut fallback_post = PostRecord::new("fb_post");
        fallback_post.content = Some("Fallback caption body".to_owned());
        let mut fb_photo = PhotoRecord::new("fb_p", "fb_post", PhotoStatus::Uploaded);
        fb_photo.dedup_key = Some("DK_FB".to_owned());
        fb_photo.media_key = Some("MK_FB".to_owned());
        fb_photo.filename = Some("u100-pfb_post-i01.jpg".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                2,
                &["fb_post".to_owned()],
                &[fb_photo],
                Some("Alb"),
                &[fallback_post],
            )
            .unwrap();

        let backlog = StartupMetadataBacklog {
            displaced_trash: Vec::new(),
            captions: vec![CaptionEntry {
                uid: "100".to_owned(),
                pid: "fb_p".to_owned(),
                dedup_key: "DK_FB".to_owned(),
                content: Some("Startup caption".to_owned()),
                posted_at: None,
                source: None,
                source_url: None,
            }],
            favorites: Vec::new(),
        };
        let bg_backend = Arc::new(MockMobileBackend::default());
        let bg_gp = MockMobileBackend::client(Arc::clone(&bg_backend));
        let bg_guard = bg_gp.begin_album_bindings().unwrap();
        let bg_worker = PostBatchWorker::start_with_options(
            Arc::clone(&bg_gp),
            Arc::clone(&db),
            None,
            None,
            2,
            Some(backlog),
        );
        bg_worker.submit_metadata(
            "100".to_owned(),
            "Alb".to_owned(),
            2,
            vec![MetadataEntry {
                pid: "fb_p".to_owned(),
                post_id: "fb_post".to_owned(),
                dedup_key: "DK_FB".to_owned(),
                photo_score: 50.0,
                caption_applied: false,
            }],
            None,
        );
        bg_worker.close(Duration::from_secs(5));
        drop(bg_guard);
        assert!(bg_worker.auth_error().is_none());
        assert_eq!(
            bg_backend.checked_album_ids.lock().unwrap().as_slice(),
            ["alb_destination"]
        );
        assert_eq!(bg_backend.captioned_items.lock().unwrap().len(), 2);

        let exp_backend = Arc::new(MockMobileBackend::default());
        exp_backend
            .auth_expire_on_trash
            .store(true, Ordering::SeqCst);
        let exp_gp = MockMobileBackend::client(exp_backend);
        let exp_worker = PostBatchWorker::start(exp_gp, Arc::clone(&db), None);
        exp_worker.submit_trash(
            vec![TrashTarget {
                uid: "1".to_owned(),
                pid: "p".to_owned(),
                dedup_key: "dk_auth".to_owned(),
            }],
            "test".to_owned(),
            "test".to_owned(),
        );
        exp_worker.close(Duration::from_secs(5));
        assert!(exp_worker.auth_error().is_some());
    }

    #[test]
    fn startup_backlog_skips_an_unverified_destination() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        db.albums
            .upsert_album_preserving_metadata(None, "Alb", None, vec!["100".to_owned()])
            .unwrap();
        db.albums
            .set_album_id("Alb", "blocked_destination")
            .unwrap();

        let mut post = PostRecord::new("blocked_post");
        post.content = Some("Blocked caption body".to_owned());
        let mut photo = PhotoRecord::new("blocked_p", "blocked_post", PhotoStatus::Uploaded);
        photo.dedup_key = Some("DK_BLOCKED".to_owned());
        photo.media_key = Some("MK_BLOCKED".to_owned());
        photo.filename = Some("u100-pblocked_post-i01.jpg".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["blocked_post".to_owned()],
                &[photo],
                Some("Alb"),
                &[post],
            )
            .unwrap();

        let backlog = StartupMetadataBacklog {
            captions: vec![CaptionEntry {
                uid: "100".to_owned(),
                pid: "blocked_p".to_owned(),
                dedup_key: "DK_BLOCKED".to_owned(),
                content: Some("Blocked caption".to_owned()),
                posted_at: None,
                source: None,
                source_url: None,
            }],
            ..Default::default()
        };
        let backend = Arc::new(MockMobileBackend::default());
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert("blocked_destination".to_owned());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let guard = gp.begin_album_bindings().unwrap();
        let worker = PostBatchWorker::start_with_options(
            Arc::clone(&gp),
            Arc::clone(&db),
            None,
            None,
            2,
            Some(backlog),
        );
        worker.close(Duration::from_secs(5));
        drop(guard);

        assert!(
            backend.captioned_items.lock().unwrap().is_empty(),
            "an unverified destination must never receive metadata mutations"
        );
        assert_eq!(
            backend.checked_album_ids.lock().unwrap().as_slice(),
            ["blocked_destination"]
        );
        assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 1);
    }

    #[test]
    fn startup_backlog_auth_expiry_aborts_without_captioning() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        db.albums
            .upsert_album_preserving_metadata(None, "Alb", None, vec!["100".to_owned()])
            .unwrap();
        db.albums
            .set_album_id("Alb", "expired_destination")
            .unwrap();

        let mut post = PostRecord::new("expired_post");
        post.content = Some("Expired caption body".to_owned());
        let mut photo = PhotoRecord::new("expired_p", "expired_post", PhotoStatus::Uploaded);
        photo.dedup_key = Some("DK_EXPIRED".to_owned());
        photo.media_key = Some("MK_EXPIRED".to_owned());
        photo.filename = Some("u100-pexpired_post-i01.jpg".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["expired_post".to_owned()],
                &[photo],
                Some("Alb"),
                &[post],
            )
            .unwrap();

        let backlog = StartupMetadataBacklog {
            captions: vec![CaptionEntry {
                uid: "100".to_owned(),
                pid: "expired_p".to_owned(),
                dedup_key: "DK_EXPIRED".to_owned(),
                content: Some("Expired caption".to_owned()),
                posted_at: None,
                source: None,
                source_url: None,
            }],
            ..Default::default()
        };
        let backend = Arc::new(MockMobileBackend::default());
        *backend.collection_error.lock().unwrap() = Some(RpcError::GoogleAuthExpired {
            message: "expired during startup verification".to_owned(),
            status_code: Some(401),
        });
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let guard = gp.begin_album_bindings().unwrap();
        let worker = PostBatchWorker::start_with_options(
            Arc::clone(&gp),
            Arc::clone(&db),
            None,
            None,
            2,
            Some(backlog),
        );
        worker.close(Duration::from_secs(5));
        drop(guard);

        assert!(worker.auth_error().is_some());
        assert!(backend.captioned_items.lock().unwrap().is_empty());
        assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 1);
    }

    #[test]
    fn startup_backlog_gates_trash_and_favorites_by_destination() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("Blocked".to_owned(), vec!["100".to_owned()]),
                ("Healthy".to_owned(), vec!["200".to_owned()]),
                ("Idle".to_owned(), vec!["300".to_owned()]),
            ],
        );
        let backlog = seed_gated_backlog(&settings, &db);
        let backend = Arc::new(MockMobileBackend::default());
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert("blocked_destination".to_owned());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let guard = gp.begin_album_bindings().unwrap();
        let worker = PostBatchWorker::start_with_options(
            Arc::clone(&gp),
            Arc::clone(&db),
            None,
            None,
            2,
            Some(backlog),
        );
        worker.close(Duration::from_secs(5));
        drop(guard);

        assert_eq!(
            backend.trashed_keys.lock().unwrap().as_slice(),
            ["dk_healthy_trash"]
        );
        let favorites = backend.favorited_keys.lock().unwrap().clone();
        assert!(favorites.contains(&("dk_healthy_fav".to_owned(), true)));
        assert!(favorites.contains(&("dk_shared_idle".to_owned(), true)));
        assert!(
            !favorites
                .iter()
                .any(|(key, _)| key == "dk_blocked_fav" || key == "dk_shared")
        );
        assert!(
            backend
                .checked_album_ids
                .lock()
                .unwrap()
                .iter()
                .any(|id| id == "idle_destination")
        );
        let pending_targets = db.photos.pending_displaced_trash_targets().unwrap();
        assert_eq!(pending_targets.len(), 1);
        assert_eq!(pending_targets[0].0, "100");
        assert_eq!(
            db.query_photo_detail("100", "blocked_fav")
                .unwrap()
                .unwrap()
                .item
                .is_favorite,
            0
        );
        assert_eq!(
            db.query_photo_detail("200", "healthy_fav")
                .unwrap()
                .unwrap()
                .item
                .is_favorite,
            1
        );
        // A key shared with the blocked album stays untouched even in the healthy album.
        assert_eq!(
            db.query_photo_detail("200", "healthy_shared")
                .unwrap()
                .unwrap()
                .item
                .is_favorite,
            0
        );
    }

    #[test]
    fn close_during_startup_verification_never_starts_a_late_mutation() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("Blocked".to_owned(), vec!["100".to_owned()]),
                ("Healthy".to_owned(), vec!["200".to_owned()]),
                ("Idle".to_owned(), vec!["300".to_owned()]),
            ],
        );
        let backlog = seed_gated_backlog(&settings, &db);
        let pending = db.photos.pending_displaced_trash_targets().unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let _guard = gp.begin_album_bindings().unwrap();
        let (entered, release) = backend.pause_next_collection();
        let worker = PostBatchWorker::start_with_options(
            Arc::clone(&gp),
            Arc::clone(&db),
            None,
            None,
            1,
            Some(backlog),
        );
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        // The first read is still blocked when close times out and detaches.
        worker.close(Duration::ZERO);
        release.send(()).unwrap();
        worker.close(Duration::from_secs(5));
        assert_eq!(backend.checked_album_ids.lock().unwrap().len(), 1);
        assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());
        assert_eq!(
            *backend.favorited_keys.lock().unwrap(),
            Vec::<(String, bool)>::new()
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            pending
        );
    }

    fn seed_gated_backlog(
        settings: &w2g_core::config::Settings,
        db: &Arc<w2g_db::SyncDatabase>,
    ) -> StartupMetadataBacklog {
        for (album, uids) in &settings.albums {
            db.albums
                .upsert_album_preserving_metadata(None, album, None, uids.clone())
                .unwrap();
        }
        db.albums
            .set_album_id("Blocked", "blocked_destination")
            .unwrap();
        db.albums
            .set_album_id("Healthy", "healthy_destination")
            .unwrap();
        db.albums.set_album_id("Idle", "idle_destination").unwrap();

        for (uid, album, pid, dedup) in [
            ("100", "Blocked", "blocked_fav", "dk_blocked_fav"),
            ("200", "Healthy", "healthy_fav", "dk_healthy_fav"),
            ("100", "Blocked", "blocked_dup", "dk_blocked_trash"),
            ("200", "Healthy", "healthy_dup", "dk_healthy_trash"),
            ("100", "Blocked", "blocked_shared", "dk_shared"),
            ("200", "Healthy", "healthy_shared", "dk_shared"),
            ("200", "Healthy", "healthy_idle_shared", "dk_shared_idle"),
            ("300", "Idle", "idle_shared", "dk_shared_idle"),
        ] {
            let post = format!("post_{pid}");
            let record = make_uploaded_record(pid, &post, &format!("mk_{pid}"), dedup, None, None);
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    std::slice::from_ref(&post),
                    &[record],
                    Some(album),
                    &[PostRecord::new(&post)],
                )
                .unwrap();
        }
        let pending = format!(
            "{}Replaced by higher-quality duplicate",
            w2g_db::DISPLACED_TRASH_PENDING_PREFIX
        );
        assert_eq!(
            db.photos
                .mark_replaced_batch(&[("100", "blocked_dup"), ("200", "healthy_dup")], &pending)
                .unwrap(),
            2
        );

        let favorite = |uid: &str, pid: &str, album: &str, dedup: &str| FavoritePhotoRow {
            uid: uid.to_owned(),
            pid: pid.to_owned(),
            post_id: format!("post_{pid}"),
            dedup_key: dedup.to_owned(),
            media_key: Some(format!("mk_{pid}")),
            filename: None,
            album_name: Some(album.to_owned()),
            photo_score: 90.0,
        };
        StartupMetadataBacklog {
            displaced_trash: vec![
                TrashTarget {
                    uid: "100".to_owned(),
                    pid: "blocked_dup".to_owned(),
                    dedup_key: "dk_blocked_trash".to_owned(),
                },
                TrashTarget {
                    uid: "200".to_owned(),
                    pid: "healthy_dup".to_owned(),
                    dedup_key: "dk_healthy_trash".to_owned(),
                },
            ],
            favorites: vec![
                favorite("100", "blocked_fav", "Blocked", "dk_blocked_fav"),
                favorite("200", "healthy_fav", "Healthy", "dk_healthy_fav"),
                favorite("200", "healthy_shared", "Healthy", "dk_shared"),
                favorite("200", "healthy_idle_shared", "Healthy", "dk_shared_idle"),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn report_missing_captions_and_post_batch_skip_applied_captions() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let mut post_rec = PostRecord::new("p1");
        post_rec.content = Some("Already applied via Stage 2".to_owned());
        let mut rec = PhotoRecord::new("pid_ok", "p1", PhotoStatus::Uploaded);
        rec.dedup_key = Some("DK_OK".to_owned());
        rec.media_key = Some("MK_OK".to_owned());
        rec.filename = Some("u100-pp1-i01.jpg".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["p1".to_owned()],
                &[rec],
                Some("Alb"),
                &[post_rec],
            )
            .unwrap();

        w2g_sync::commit::metadata::report_missing_captions(&db, "100", "Alb", 1, &[]);

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let worker = PostBatchWorker::start(gp, Arc::clone(&db), None);
        worker.submit_metadata(
            "100".to_owned(),
            "Alb".to_owned(),
            1,
            vec![MetadataEntry {
                pid: "pid_ok".to_owned(),
                post_id: "p1".to_owned(),
                dedup_key: "DK_OK".to_owned(),
                photo_score: 95.0,
                caption_applied: true,
            }],
            Some(75.0),
        );
        worker.close(Duration::from_secs(5));
        assert!(worker.auth_error().is_none());
        assert_eq!(
            *backend.captioned_items.lock().unwrap(),
            Vec::<(String, String)>::new()
        );
        assert_eq!(backend.favorited_keys.lock().unwrap().len(), 1);
    }

    #[test]
    fn post_batch_graceful_stop_skips_metadata_but_runs_trash() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let mut post_rec = PostRecord::new("p_stop");
        post_rec.content = Some("Should skip RPC on graceful stop".to_owned());
        let mut rec = PhotoRecord::new("pid_stop", "p_stop", PhotoStatus::Uploaded);
        rec.dedup_key = Some("DK_STOP".to_owned());
        rec.media_key = Some("MK_STOP".to_owned());
        rec.filename = Some("u100-pp_stop-i01.jpg".to_owned());
        rec.photo_score = 95.0;
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["p_stop".to_owned()],
                &[rec],
                Some("Alb"),
                &[post_rec],
            )
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let stop = StopEvent::new();
        let worker = PostBatchWorker::start_with_options(
            gp,
            Arc::clone(&db),
            Some(stop.clone()),
            None,
            2,
            None,
        );

        stop.set();
        worker.notify_stop();
        worker.submit_metadata(
            "100".to_owned(),
            "Alb".to_owned(),
            1,
            vec![MetadataEntry {
                pid: "pid_stop".to_owned(),
                post_id: "p_stop".to_owned(),
                dedup_key: "DK_STOP".to_owned(),
                photo_score: 95.0,
                caption_applied: false,
            }],
            Some(75.0),
        );
        worker.submit_trash(
            vec![TrashTarget {
                uid: "100".to_owned(),
                pid: "pid_old".to_owned(),
                dedup_key: "dk_trash".to_owned(),
            }],
            "test".to_owned(),
            "test".to_owned(),
        );
        worker.close(Duration::from_secs(5));

        assert!(worker.auth_error().is_none());
        assert_eq!(
            *backend.captioned_items.lock().unwrap(),
            Vec::<(String, String)>::new()
        );
        assert_eq!(
            *backend.favorited_keys.lock().unwrap(),
            Vec::<(String, bool)>::new()
        );
        assert_eq!(
            backend.trashed_keys.lock().unwrap().as_slice(),
            &["dk_trash"]
        );
    }

    #[test]
    fn post_batch_google_auth_expired_signals_run_abort() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let pb_abort = Arc::new(RunAbort::new(Arc::new(GracefulShutdown::new())));
        let (pb_tx, pb_rx) = std::sync::mpsc::channel();
        let pb_tx = Mutex::new(Some(pb_tx));
        pb_abort.register_waker(move || {
            let sender = pb_tx.lock().unwrap().take();
            if let Some(tx) = sender {
                let _ = tx.send(());
            }
        });
        let pb_backend = Arc::new(MockMobileBackend::default());
        pb_backend
            .auth_expire_on_trash
            .store(true, Ordering::SeqCst);
        let pb_gp = MockMobileBackend::client(pb_backend);
        let abort_for_cb = Arc::clone(&pb_abort);
        let worker = PostBatchWorker::start_with_fatal_auth_hook(
            pb_gp,
            db,
            Some(pb_abort.stop_event().clone()),
            Some(pb_abort.force_event().clone()),
            1,
            None,
            Arc::new(move |err| {
                abort_for_cb
                    .record_fatal_abort(w2g_sync::error::SyncError::from_gphotos(err.clone()));
            }),
        );
        worker.submit_trash(
            vec![TrashTarget {
                uid: "100".to_owned(),
                pid: "pid_t".to_owned(),
                dedup_key: "dk_t".to_owned(),
            }],
            "test".to_owned(),
            "test".to_owned(),
        );
        assert!(pb_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert!(pb_abort.should_abort());
        assert!(pb_abort.has_abort_error());
        assert!(
            pb_abort
                .take_abort_error()
                .unwrap()
                .is_google_auth_expired()
        );
        worker.close(Duration::from_secs(5));
    }

    struct BlockingTrashBackend {
        inner: Arc<MockMobileBackend>,
        trash_calls: Arc<AtomicUsize>,
        entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        release_rx: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl RpcBackend for BlockingTrashBackend {
        fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }

        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            self.inner.upload_file(data, sha_hash_b64, file_size)
        }

        fn commit_upload(
            &self,
            item: &CommitItem,
            quality: UploadQuality,
        ) -> Result<String, RpcError> {
            self.inner.commit_upload(item, quality)
        }

        fn commit_uploads(
            &self,
            items: &[CommitItem],
            quality: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            self.inner.commit_uploads(items, quality)
        }

        fn create_album(
            &self,
            album_name: &str,
            media_keys: &[String],
        ) -> Result<String, RpcError> {
            self.inner.create_album(album_name, media_keys)
        }

        fn add_media_to_album(
            &self,
            album_media_key: &str,
            media_keys: &[String],
        ) -> Result<(), RpcError> {
            self.inner.add_media_to_album(album_media_key, media_keys)
        }

        fn get_library_state(&self, sync_token: &str) -> Result<LibraryPage, RpcError> {
            self.inner.get_library_state(sync_token)
        }

        fn get_library_page_init(&self, resume_token: &str) -> Result<LibraryPage, RpcError> {
            self.inner.get_library_page_init(resume_token)
        }

        fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
            self.inner.set_item_caption(dedup_key, caption)
        }

        fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
            self.inner.set_favorite(dedup_key, is_favorite)
        }

        fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
            self.inner.set_favorites(dedup_keys, is_favorite)
        }

        fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
            self.trash_calls.fetch_add(1, Ordering::SeqCst);
            let entered = self.entered_tx.lock().unwrap().take();
            if let Some(tx) = entered {
                let _ = tx.send(());
            }
            let _ = self
                .release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2));
            self.inner.move_remote_media_to_trash(dedup_keys)
        }

        fn enter_priority_scope(&self) -> Option<PriorityGuard<'_>> {
            self.inner.enter_priority_scope()
        }
    }

    #[test]
    fn post_batch_immediate_abort_clears_unstarted_pool_items() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let trash_calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gp = Arc::new(
            GPhotosClient::with_backend(
                "auth=mock",
                Arc::new(BlockingTrashBackend {
                    inner: Arc::new(MockMobileBackend::default()),
                    trash_calls: Arc::clone(&trash_calls),
                    entered_tx: Mutex::new(Some(entered_tx)),
                    release_rx: Mutex::new(release_rx),
                }),
            )
            .with_retry_sleeps(false),
        );
        let worker = Arc::new(PostBatchWorker::start_with_options(
            gp, db, None, None, 1, None,
        ));
        for idx in 1..=5 {
            worker.submit_trash(
                vec![TrashTarget {
                    uid: "100".to_owned(),
                    pid: format!("pid_{idx}"),
                    dedup_key: format!("dk_{idx}"),
                }],
                "test".to_owned(),
                "test".to_owned(),
            );
        }

        assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

        let w_close = Arc::clone(&worker);
        let closer = std::thread::spawn(move || {
            w_close.close(Duration::ZERO);
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while worker.pending_jobs() > 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(worker.pending_jobs(), 0);

        let _ = release_tx.send(());
        closer.join().unwrap();
        assert_eq!(trash_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn close_timeout_joins_worker_after_abort_grace() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let trash_calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gp = Arc::new(
            GPhotosClient::with_backend(
                "auth=mock",
                Arc::new(BlockingTrashBackend {
                    inner: Arc::new(MockMobileBackend::default()),
                    trash_calls: Arc::clone(&trash_calls),
                    entered_tx: Mutex::new(Some(entered_tx)),
                    release_rx: Mutex::new(release_rx),
                }),
            )
            .with_retry_sleeps(false),
        );
        let worker = PostBatchWorker::start_with_options(gp, Arc::clone(&db), None, None, 1, None);
        worker.submit_trash(
            vec![TrashTarget {
                uid: "100".to_owned(),
                pid: "pid_grace".to_owned(),
                dedup_key: "dk_grace".to_owned(),
            }],
            "test".to_owned(),
            "test".to_owned(),
        );
        assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

        // Release after close()'s 30ms timeout expires so it relies on POST_ABORT_JOIN_GRACE.
        let unblocker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            let _ = release_tx.send(());
        });
        worker.close(Duration::from_millis(30));
        unblocker.join().unwrap();

        assert_eq!(Arc::strong_count(&db), 1);
    }

    #[test]
    fn drop_without_close_signals_abort() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let trash_calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gp = Arc::new(
            GPhotosClient::with_backend(
                "auth=mock",
                Arc::new(BlockingTrashBackend {
                    inner: Arc::new(MockMobileBackend::default()),
                    trash_calls: Arc::clone(&trash_calls),
                    entered_tx: Mutex::new(Some(entered_tx)),
                    release_rx: Mutex::new(release_rx),
                }),
            )
            .with_retry_sleeps(false),
        );
        let worker = PostBatchWorker::start_with_options(gp, Arc::clone(&db), None, None, 1, None);
        for idx in 1..=5 {
            worker.submit_trash(
                vec![TrashTarget {
                    uid: "100".to_owned(),
                    pid: format!("pid_drop_{idx}"),
                    dedup_key: format!("dk_drop_{idx}"),
                }],
                "test".to_owned(),
                "test".to_owned(),
            );
        }
        assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

        drop(worker);
        let _ = release_tx.send(());

        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&db) > 1 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(Arc::strong_count(&db), 1);
        assert_eq!(trash_calls.load(Ordering::SeqCst), 1);
    }

    struct CoalescingFavoriteBackend {
        inner: Arc<MockMobileBackend>,
        hold_count: usize,
        seen_calls: AtomicUsize,
        entered_tx: std::sync::mpsc::Sender<()>,
        release_rx: Mutex<std::sync::mpsc::Receiver<()>>,
        single_calls: Mutex<Vec<String>>,
        batch_calls: Mutex<Vec<Vec<String>>>,
    }

    impl CoalescingFavoriteBackend {
        fn maybe_hold(&self) {
            if self.seen_calls.fetch_add(1, Ordering::SeqCst) < self.hold_count {
                let _ = self.entered_tx.send(());
                let _ = self
                    .release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            }
        }
    }

    impl RpcBackend for CoalescingFavoriteBackend {
        fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }
        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            self.inner.upload_file(data, sha_hash_b64, file_size)
        }
        fn commit_upload(
            &self,
            item: &CommitItem,
            quality: UploadQuality,
        ) -> Result<String, RpcError> {
            self.inner.commit_upload(item, quality)
        }
        fn commit_uploads(
            &self,
            items: &[CommitItem],
            quality: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            self.inner.commit_uploads(items, quality)
        }
        fn create_album(
            &self,
            album_name: &str,
            media_keys: &[String],
        ) -> Result<String, RpcError> {
            self.inner.create_album(album_name, media_keys)
        }
        fn add_media_to_album(
            &self,
            album_media_key: &str,
            media_keys: &[String],
        ) -> Result<(), RpcError> {
            self.inner.add_media_to_album(album_media_key, media_keys)
        }
        fn get_library_state(&self, sync_token: &str) -> Result<LibraryPage, RpcError> {
            self.inner.get_library_state(sync_token)
        }
        fn get_library_page_init(&self, resume_token: &str) -> Result<LibraryPage, RpcError> {
            self.inner.get_library_page_init(resume_token)
        }
        fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
            self.inner.set_item_caption(dedup_key, caption)
        }
        fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
            self.maybe_hold();
            self.single_calls.lock().unwrap().push(dedup_key.to_owned());
            self.inner.set_favorite(dedup_key, is_favorite)
        }
        fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
            self.maybe_hold();
            self.batch_calls.lock().unwrap().push(dedup_keys.to_vec());
            self.inner.set_favorites(dedup_keys, is_favorite)
        }
        fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
            self.inner.move_remote_media_to_trash(dedup_keys)
        }
        fn enter_priority_scope(&self) -> Option<PriorityGuard<'_>> {
            self.inner.enter_priority_scope()
        }
    }

    fn seed_favorite_test_photo(
        db: &w2g_db::core::SyncDatabase,
        uid: &str,
        album: &str,
        pid: &str,
        dk: &str,
        status: PhotoStatus,
    ) {
        let mut rec = PhotoRecord::new(pid, "p1", status);
        rec.dedup_key = Some(dk.to_owned());
        rec.media_key = Some(format!("MK_{pid}"));
        rec.filename = Some(format!("u{uid}-pp1-{pid}.jpg"));
        rec.photo_score = 95.0;
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["p1".to_owned()],
                &[rec],
                Some(album),
                &[PostRecord::new("p1")],
            )
            .unwrap();
    }

    #[test]
    fn post_batch_coalesces_queued_favorites_and_skips_retired_photos() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("AlbA".to_owned(), vec!["100".to_owned()]),
                ("AlbB".to_owned(), vec!["200".to_owned()]),
            ],
        );

        seed_favorite_test_photo(&db, "100", "AlbA", "pid_h1", "DK_H1", PhotoStatus::Uploaded);
        seed_favorite_test_photo(&db, "100", "AlbA", "pid_h2", "DK_H2", PhotoStatus::Uploaded);
        seed_favorite_test_photo(&db, "100", "AlbA", "pid_c1", "DK_C1", PhotoStatus::Uploaded);
        seed_favorite_test_photo(&db, "200", "AlbB", "pid_c2", "DK_C2", PhotoStatus::Uploaded);
        seed_favorite_test_photo(&db, "200", "AlbB", "pid_tr", "DK_TR", PhotoStatus::Trashed);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let backend = Arc::new(CoalescingFavoriteBackend {
            inner: Arc::new(MockMobileBackend::default()),
            hold_count: 2,
            seen_calls: AtomicUsize::new(0),
            entered_tx,
            release_rx: Mutex::new(release_rx),
            single_calls: Mutex::new(Vec::new()),
            batch_calls: Mutex::new(Vec::new()),
        });
        let backend_handle = Arc::clone(&backend);
        let rpc_backend: Arc<dyn RpcBackend> = backend_handle;
        let gp = Arc::new(
            GPhotosClient::with_backend("auth=mock", rpc_backend).with_retry_sleeps(false),
        );
        let worker = PostBatchWorker::start_with_options(gp, Arc::clone(&db), None, None, 2, None);

        let fav_entry = |pid: &str, dk: &str| MetadataEntry {
            pid: pid.to_owned(),
            post_id: "p1".to_owned(),
            dedup_key: dk.to_owned(),
            photo_score: 95.0,
            caption_applied: true,
        };

        // Saturate both in-flight favorite slots so subsequent jobs accumulate in `meta_rx`.
        worker.submit_metadata(
            "100".to_owned(),
            "AlbA".to_owned(),
            1,
            vec![fav_entry("pid_h1", "DK_H1")],
            Some(75.0),
        );
        assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

        worker.submit_metadata(
            "100".to_owned(),
            "AlbA".to_owned(),
            2,
            vec![fav_entry("pid_h2", "DK_H2")],
            Some(75.0),
        );
        assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

        // Queue three pure-favorite jobs across two UIDs (including an already-trashed photo).
        worker.submit_metadata(
            "100".to_owned(),
            "AlbA".to_owned(),
            3,
            vec![fav_entry("pid_c1", "DK_C1")],
            Some(75.0),
        );
        worker.submit_metadata(
            "200".to_owned(),
            "AlbB".to_owned(),
            1,
            vec![fav_entry("pid_c2", "DK_C2")],
            Some(75.0),
        );
        worker.submit_metadata(
            "200".to_owned(),
            "AlbB".to_owned(),
            2,
            vec![fav_entry("pid_tr", "DK_TR")],
            Some(75.0),
        );

        let _ = release_tx.send(());
        let _ = release_tx.send(());
        worker.close(Duration::from_secs(5));

        assert!(worker.auth_error().is_none());
        assert_eq!(worker.pending_jobs(), 0);
        let batches = backend.batch_calls.lock().unwrap().clone();
        assert_eq!(batches, vec![vec!["DK_C1".to_owned(), "DK_C2".to_owned()]]);
        let singles = backend.single_calls.lock().unwrap().clone();
        assert!(!singles.iter().any(|k| k == "DK_TR"));

        assert_eq!(
            db.query_photo_detail("100", "pid_c1")
                .unwrap()
                .unwrap()
                .item
                .is_favorite,
            1
        );
        assert_eq!(
            db.query_photo_detail("200", "pid_c2")
                .unwrap()
                .unwrap()
                .item
                .is_favorite,
            1
        );
        assert_eq!(
            db.query_photo_detail("200", "pid_tr")
                .unwrap()
                .unwrap()
                .item
                .is_favorite,
            0
        );
    }
}
