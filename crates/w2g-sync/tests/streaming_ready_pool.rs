//! End-to-end offline tests for the decoupled `ReadyPool` + `AutoBalancer` streaming pipeline.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::{GracefulShutdown, StopEvent};
    use w2g_db::records::{PendingPhoto, PostRecord};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::client::{GPhotosClient, RpcBackend};
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_media::face_filter::FaceVerdict;
    use w2g_sync::ports::MediaDownloader;
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};
    use w2g_weibo::cdn::MediaFetchError;

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_patterned_jpeg,
        make_test_jpeg, temp_settings_and_db,
    };

    #[test]
    fn explicit_uid_scope_drains_only_selected_pending_photos() {
        let dir = TempDir::new().unwrap();
        let album = "Scoped import";
        let uids = vec!["u_chosen".to_owned(), "u_sibling".to_owned()];
        let (mut settings, db) =
            temp_settings_and_db(dir.path(), vec![(album.to_owned(), vec![uids[0].clone()])]);
        settings.scoped = true;
        db.albums
            .upsert_album_preserving_metadata(None, album, None, uids.clone())
            .unwrap();
        db.albums.set_album_id(album, "scope-mock-album").unwrap();

        let media = Arc::new(MockMedia::default());
        for (uid, pid, ts, seed) in [
            ("u_chosen", "scoped_chosen", 100.0, 11),
            ("u_sibling", "scoped_sibling", 200.0, 79),
        ] {
            let jpg = make_patterned_jpeg(200, 200, seed);
            media.previews.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            media.originals.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
                Ok(Some(jpg)),
            );
            let post_id = format!("post_{pid}");
            let mut post = PostRecord::new(&post_id);
            post.posted_ts = Some(ts);
            db.discovery
                .add_pending(
                    uid,
                    &[post_id.as_str()],
                    &[PendingPhoto::new(pid, &post_id, None, 1, 1)],
                    &[post],
                )
                .unwrap();
        }
        let backend = Arc::new(MockMobileBackend::default());
        let run = |settings: &w2g_core::config::Settings| {
            run_sync_with_deps_options(
                settings,
                SyncDeps {
                    db: Arc::clone(&db),
                    weibo: Arc::new(MockWeibo::default()),
                    gp_client: MockMobileBackend::client(Arc::clone(&backend)),
                    media: Arc::<MockMedia>::clone(&media),
                    face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                    shutdown: Arc::new(GracefulShutdown::new()),
                    report_interval_secs: None,
                    batch_progress: None,
                    activity: None,
                },
                None,
                true,
                SyncRunOptions {
                    skip_discovery: true,
                    skip_startup_metadata: true,
                    ..SyncRunOptions::default()
                },
            )
            .unwrap()
        };

        assert_eq!(run(&settings).uploaded, 1);
        assert_eq!(
            db.discovery
                .count_pending_photos(Some("u_sibling"))
                .unwrap(),
            1,
            "a newer pending photo from the unselected UID must remain untouched"
        );
        assert_eq!(
            db.discovery.count_pending_photos(Some("u_chosen")).unwrap(),
            0
        );
        assert_eq!(run(&settings).uploaded, 0);
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        let attached = {
            let added = backend.added_to_album.lock().unwrap();
            assert_eq!(added.len(), 1);
            assert_eq!(added[0].0, "scope-mock-album");
            added[0].1.clone()
        };
        let selected = db
            .query_photo_detail("u_chosen", "scoped_chosen")
            .unwrap()
            .unwrap();
        assert_eq!(attached, vec![selected.media_key.unwrap()]);

        settings.scoped = false;
        settings.albums[0].1 = uids;
        assert_eq!(run(&settings).uploaded, 1);
        assert_eq!(
            db.discovery
                .count_pending_photos(Some("u_sibling"))
                .unwrap(),
            0
        );
        assert_eq!(backend.committed_items.lock().unwrap().len(), 2);
    }

    struct SignalGate {
        released: Mutex<bool>,
        cv: Condvar,
    }

    impl SignalGate {
        fn new() -> Self {
            Self {
                released: Mutex::new(false),
                cv: Condvar::new(),
            }
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.cv.notify_all();
        }

        fn wait_timeout(&self, timeout: Duration) -> bool {
            let mut guard = self.released.lock().unwrap();
            let deadline = Instant::now() + timeout;
            while !*guard {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return false;
                }
                guard = self.cv.wait_timeout(guard, rem).unwrap().0;
            }
            true
        }
    }

    struct DistinctPerUrlMedia {
        images: Mutex<HashMap<String, Vec<u8>>>,
        straggler_gate: Option<Arc<SignalGate>>,
        straggler_unblocked: AtomicBool,
    }

    impl MediaDownloader for DistinctPerUrlMedia {
        fn fetch_preview_bytes(&self, url: &str, _stop: Option<&StopEvent>) -> Option<Vec<u8>> {
            if url.contains("straggler_0")
                && let Some(ref gate) = self.straggler_gate
            {
                let ok = gate.wait_timeout(Duration::from_secs(5));
                self.straggler_unblocked.store(ok, Ordering::Release);
            }
            self.images.lock().unwrap().get(url).cloned()
        }

        fn fetch_image_bytes(
            &self,
            url: &str,
            _stop: Option<&StopEvent>,
        ) -> Result<Option<Vec<u8>>, MediaFetchError> {
            Ok(self.images.lock().unwrap().get(url).cloned())
        }

        fn fetch_live_video_bytes(
            &self,
            _url: &str,
            _stop: Option<&StopEvent>,
        ) -> Result<Option<Vec<u8>>, MediaFetchError> {
            Ok(None)
        }
    }

    struct CountingStageRpc {
        inner: Arc<MockMobileBackend>,
        stage_uploads: AtomicUsize,
        release_threshold: usize,
        straggler_gate: Arc<SignalGate>,
        commit_batch_sizes: Mutex<Vec<usize>>,
    }

    impl RpcBackend for CountingStageRpc {
        fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }

        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            let count = self.stage_uploads.fetch_add(1, Ordering::AcqRel) + 1;
            if count >= self.release_threshold {
                self.straggler_gate.release();
            }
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
            self.commit_batch_sizes.lock().unwrap().push(items.len());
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

        fn get_collection_page(
            &self,
            album_id: &str,
            token: &str,
        ) -> Result<serde_json::Value, RpcError> {
            self.inner.get_collection_page(album_id, token)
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
            self.inner.move_remote_media_to_trash(dedup_keys)
        }

        fn reorder_collection_by_timestamp(
            &self,
            album_id: &str,
            descending: bool,
        ) -> Result<serde_json::Value, RpcError> {
            self.inner
                .reorder_collection_by_timestamp(album_id, descending)
        }
    }

    fn seed_straggler_pack_album(db: &w2g_db::core::SyncDatabase) -> HashMap<String, Vec<u8>> {
        db.albums
            .ensure_runtime_album_for_uids("PackAlb", &["u_pack".to_owned()])
            .unwrap();
        let mut post_ids = Vec::new();
        let mut pending = Vec::new();
        let mut posts = Vec::new();
        let mut images = HashMap::new();
        let rejected_jpg = make_test_jpeg(96, 96, 15, 15, 15);

        for i in 0..60_u8 {
            let pid = if i == 0 {
                "straggler_0".to_owned()
            } else if i <= 10 {
                format!("rej_{i}")
            } else {
                format!("m_{i}")
            };
            let jpg = if i > 0 && i <= 10 {
                rejected_jpg.clone()
            } else {
                make_patterned_jpeg(128, 128, i.wrapping_mul(4).wrapping_add(3))
            };
            images.insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            images.insert(format!("https://wx1.sinaimg.cn/large/{pid}.jpg"), jpg);

            let post_id = format!("p_{i:03}");
            let mut ph = PendingPhoto::new(&pid, &post_id, None, 1, 1);
            ph.taken_ts = Some(10_000.0 - f64::from(i));
            let mut pr = PostRecord::new(&post_id);
            pr.posted_ts = Some(10_000.0 - f64::from(i));
            pending.push(ph);
            posts.push(pr);
            post_ids.push(post_id);
        }
        db.discovery
            .record_discovery_page("u_pack", &post_ids, &pending, None, true, &posts)
            .unwrap();
        images
    }

    #[test]
    fn single_album_straggler_bypasses_and_packs_full_commit_batch() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("PackAlb".to_owned(), vec!["u_pack".to_owned()])],
        );
        settings.runtime.download_ceiling = 8;
        settings.runtime.upload_ceiling = 8;
        settings.runtime.cpu_threads = 4;
        settings.runtime.ready_pool_mb = 64;
        settings.discovery.wall_page_delay = 0.0;

        let images = seed_straggler_pack_album(&db);

        let face = Arc::new(MockFaceAnalyzer::default());
        face.verdict_by_width
            .lock()
            .unwrap()
            .insert(96, FaceVerdict::NoFace);

        let straggler_gate = Arc::new(SignalGate::new());
        let media = Arc::new(DistinctPerUrlMedia {
            images: Mutex::new(images),
            straggler_gate: Some(Arc::clone(&straggler_gate)),
            straggler_unblocked: AtomicBool::new(false),
        });
        let mock_inner = Arc::new(MockMobileBackend::default());
        let rpc = Arc::new(CountingStageRpc {
            inner: Arc::clone(&mock_inner),
            stage_uploads: AtomicUsize::new(0),
            release_threshold: 12,
            straggler_gate,
            commit_batch_sizes: Mutex::new(Vec::new()),
        });
        let backend_dyn: Arc<dyn RpcBackend> = Arc::<CountingStageRpc>::clone(&rpc);
        let media_dyn: Arc<dyn MediaDownloader> = Arc::<DistinctPerUrlMedia>::clone(&media);
        let gp_client = Arc::new(
            GPhotosClient::with_backend("auth=mock", backend_dyn).with_retry_sleeps(false),
        );

        crate::support::bind_test_destinations(&settings, &db);
        let stats = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client,
                media: media_dyn,
                face_filter: Some(face),
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..SyncRunOptions::default()
            },
        )
        .unwrap();

        assert!(
            media.straggler_unblocked.load(Ordering::Acquire),
            "fast photos must reach Stage 1 upload while straggler_0 is still blocked"
        );
        assert_eq!(stats.no_face, 10);
        assert_eq!(stats.uploaded + stats.duplicates, 50);
        assert!(
            stats.uploaded >= 40,
            "expected >=40 distinct uploads, got {}",
            stats.uploaded
        );
        assert_eq!(
            db.discovery.count_pending_photos(Some("u_pack")).unwrap(),
            0
        );
        assert!(
            db.discovery
                .get_user_state("u_pack")
                .unwrap()
                .full_sync_completed
        );

        let sizes = rpc.commit_batch_sizes.lock().unwrap().clone();
        assert_ne!(sizes.len(), 0);
        assert!(
            sizes.len() <= 3,
            "expected tightly packed commit RPCs, got {sizes:?}"
        );
    }

    #[test]
    fn streaming_phash_arbitration_keeps_higher_quality_copy_across_concurrent_items() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![(
                "DedupAlb".to_owned(),
                vec!["u_dd_1".to_owned(), "u_dd_2".to_owned()],
            )],
        );
        settings.runtime.download_ceiling = 4;
        settings.runtime.upload_ceiling = 2;
        settings.discovery.wall_page_delay = 0.0;

        db.albums
            .ensure_runtime_album_for_uids("DedupAlb", &["u_dd_1".to_owned(), "u_dd_2".to_owned()])
            .unwrap();
        // Build two resolutions of the SAME low-frequency block image (cross-UID Hamming <= 6).
        let base_img =
            image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 320, |x, y| {
                let bx = x / 64;
                let by = y / 64;
                let luma = (((bx * 3 + by * 5 + (bx ^ by)) % 5) * 55 + 20) as u8;
                image::Rgb([luma, luma.wrapping_add(30), 255 - luma])
            }));
        let high_jpg = crate::support::encode_resized_jpeg(&base_img, 320);
        let low_jpg = crate::support::encode_resized_jpeg(&base_img, 160);
        let h_low = w2g_media::phash::compute_phash_from_bytes(&low_jpg).unwrap();
        let h_high = w2g_media::phash::compute_phash_from_bytes(&high_jpg).unwrap();
        let dist = w2g_media::phash_index::hamming_distance(h_low, h_high);
        assert!(dist <= 6, "expected matching pHashes (dist={dist})");

        let media = Arc::new(MockMedia::default());
        for (pid, jpg) in [("dup_low", low_jpg), ("dup_high", high_jpg)] {
            media.previews.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            media.originals.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
                Ok(Some(jpg)),
            );
        }

        let mut p1 = PendingPhoto::new("dup_low", "pd_1", None, 1, 1);
        p1.taken_ts = Some(200.0);
        let mut p2 = PendingPhoto::new("dup_high", "pd_2", None, 1, 1);
        p2.taken_ts = Some(100.0);
        let mut r1 = PostRecord::new("pd_1");
        r1.posted_ts = Some(200.0);
        let mut r2 = PostRecord::new("pd_2");
        r2.posted_ts = Some(100.0);
        db.discovery
            .record_discovery_page("u_dd_1", &["pd_1"], &[p1], None, true, &[r1])
            .unwrap();
        db.discovery
            .record_discovery_page("u_dd_2", &["pd_2"], &[p2], None, true, &[r2])
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        let gp_client = MockMobileBackend::client(Arc::clone(&backend));

        crate::support::bind_test_destinations(&settings, &db);
        let stats = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client,
                media,
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..SyncRunOptions::default()
            },
        )
        .unwrap();

        assert_eq!(db.discovery.count_pending_photos(None).unwrap(), 0);
        assert_eq!(
            db.query_photo_detail("u_dd_2", "dup_high")
                .unwrap()
                .unwrap()
                .item
                .status,
            PhotoStatus::Uploaded.as_str()
        );
        assert_eq!(
            db.query_photo_detail("u_dd_1", "dup_low")
                .unwrap()
                .unwrap()
                .item
                .status,
            PhotoStatus::Duplicate.as_str()
        );
        assert!(stats.uploaded >= 1);
        assert!(
            db.discovery
                .get_user_state("u_dd_1")
                .unwrap()
                .full_sync_completed
        );
        assert!(
            db.discovery
                .get_user_state("u_dd_2")
                .unwrap()
                .full_sync_completed
        );
    }

    struct StopTriggerRpc {
        inner: Arc<MockMobileBackend>,
        shutdown: Arc<GracefulShutdown>,
        seen: AtomicUsize,
        stop_after: usize,
    }

    impl RpcBackend for StopTriggerRpc {
        fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }

        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            let n = self.seen.fetch_add(1, Ordering::AcqRel) + 1;
            if n == self.stop_after {
                self.shutdown.request_stop("test stop");
            }
            if n > self.stop_after {
                let _ = self
                    .shutdown
                    .stop_event
                    .wait_timeout(Duration::from_millis(50));
            }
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

        fn get_collection_page(
            &self,
            album_id: &str,
            token: &str,
        ) -> Result<serde_json::Value, RpcError> {
            self.inner.get_collection_page(album_id, token)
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
            self.inner.move_remote_media_to_trash(dedup_keys)
        }

        fn reorder_collection_by_timestamp(
            &self,
            album_id: &str,
            descending: bool,
        ) -> Result<serde_json::Value, RpcError> {
            self.inner
                .reorder_collection_by_timestamp(album_id, descending)
        }
    }

    #[test]
    fn graceful_stop_mid_stream_discards_ready_pool_without_losing_pending_rows() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("StopAlb".to_owned(), vec!["u_stop".to_owned()])],
        );
        settings.runtime.download_ceiling = 4;
        settings.runtime.upload_ceiling = 2;
        settings.discovery.wall_page_delay = 0.0;

        db.albums
            .ensure_runtime_album_for_uids("StopAlb", &["u_stop".to_owned()])
            .unwrap();
        let mut post_ids = Vec::new();
        let mut pending = Vec::new();
        let mut posts = Vec::new();
        let media = Arc::new(MockMedia::default());
        for i in 0..20_u8 {
            let pid = format!("sp_{i:02}");
            let post_id = format!("ps_{i:02}");
            let jpg = make_patterned_jpeg(200, 200, i.wrapping_mul(11).wrapping_add(5));
            media.previews.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            media.originals.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
                Ok(Some(jpg)),
            );
            let mut ph = PendingPhoto::new(&pid, &post_id, None, 1, 1);
            ph.taken_ts = Some(1000.0 - f64::from(i));
            let mut pr = PostRecord::new(&post_id);
            pr.posted_ts = Some(1000.0 - f64::from(i));
            pending.push(ph);
            posts.push(pr);
            post_ids.push(post_id);
        }
        db.discovery
            .record_discovery_page("u_stop", &post_ids, &pending, None, true, &posts)
            .unwrap();

        let shutdown = Arc::new(GracefulShutdown::new());
        let rpc: Arc<dyn RpcBackend> = Arc::new(StopTriggerRpc {
            inner: Arc::new(MockMobileBackend::default()),
            shutdown: Arc::clone(&shutdown),
            seen: AtomicUsize::new(0),
            stop_after: 2,
        });
        let gp_client =
            Arc::new(GPhotosClient::with_backend("auth=mock", rpc).with_retry_sleeps(false));
        let media_dyn: Arc<dyn MediaDownloader> = Arc::<MockMedia>::clone(&media);

        let t0 = Instant::now();
        crate::support::bind_test_destinations(&settings, &db);
        let _ = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client,
                media: media_dyn,
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown,
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..SyncRunOptions::default()
            },
        )
        .unwrap();
        assert!(t0.elapsed() < Duration::from_secs(3));
        assert!(
            !db.discovery
                .get_user_state("u_stop")
                .unwrap()
                .full_sync_completed
        );
        let pending_after_stop = db.discovery.count_pending_photos(Some("u_stop")).unwrap();
        assert!(
            pending_after_stop > 0,
            "expected uncommitted items to stay pending in DB"
        );

        // Resume run completes every remaining item cleanly.
        let stats2 = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client: MockMobileBackend::client(Arc::new(MockMobileBackend::default())),
                media,
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..SyncRunOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            db.discovery.count_pending_photos(Some("u_stop")).unwrap(),
            0
        );
        assert!(
            db.discovery
                .get_user_state("u_stop")
                .unwrap()
                .full_sync_completed
        );
        assert_eq!(
            stats2.uploaded + stats2.duplicates,
            usize::try_from(pending_after_stop).unwrap() as u64
        );
    }

    #[test]
    fn interleaved_attach_pending_recovers_without_reupload_or_fragmenting_normal_batch() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("AttachMixAlb".to_owned(), vec!["u_ap".to_owned()])],
        );
        settings.runtime.download_ceiling = 6;
        settings.runtime.upload_ceiling = 6;
        settings.runtime.ready_pool_mb = 64;
        settings.discovery.wall_page_delay = 0.0;

        db.albums
            .ensure_runtime_album_for_uids("AttachMixAlb", &["u_ap".to_owned()])
            .unwrap();
        let mut post_ids = Vec::new();
        let mut pending = Vec::new();
        let mut posts = Vec::new();
        let mut images = HashMap::new();
        for i in 0..13_u8 {
            let pid = if i == 6 {
                "ap_mid".to_owned()
            } else {
                format!("norm_{i}")
            };
            let jpg = make_patterned_jpeg(200, 200, i.wrapping_mul(11).wrapping_add(5));
            images.insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            images.insert(format!("https://wx1.sinaimg.cn/large/{pid}.jpg"), jpg);

            let post_id = format!("p_ap_{i:02}");
            let mut ph = PendingPhoto::new(&pid, &post_id, None, 1, 1);
            ph.taken_ts = Some(20_000.0 - f64::from(i));
            let mut pr = PostRecord::new(&post_id);
            pr.posted_ts = Some(20_000.0 - f64::from(i));
            pending.push(ph);
            posts.push(pr);
            post_ids.push(post_id);
        }
        db.discovery
            .record_discovery_page("u_ap", &post_ids, &pending, None, true, &posts)
            .unwrap();

        // Two interrupted commits: one returned a key, one lost its reply before a CDN change.
        let mut ap_rec =
            w2g_db::records::PhotoRecord::new("ap_mid", "p_ap_06", PhotoStatus::Pending);
        ap_rec.media_key = Some("mk_preexisting_ap".to_owned());
        ap_rec.last_error = Some("network timeout during later retry".to_owned());
        let old_sha1 = w2g_gphotos::dedup::calculate_sha1_hash(b"previous CDN bytes").0;
        let old_key = w2g_gphotos::dedup::sha1_bytes_to_dedup_key(&old_sha1);
        let mut intent =
            w2g_db::records::PhotoRecord::new("norm_7", "p_ap_07", PhotoStatus::Pending);
        intent.dedup_key = Some(old_key.clone());
        let empty_posts: &[&str] = &[];
        db.photos
            .record_batch_sync(
                "u_ap",
                1,
                empty_posts,
                &[ap_rec, intent],
                Some("AttachMixAlb"),
                &[],
            )
            .unwrap();

        let media = Arc::new(DistinctPerUrlMedia {
            images: Mutex::new(images),
            straggler_gate: None,
            straggler_unblocked: AtomicBool::new(false),
        });
        let mock_inner = Arc::new(MockMobileBackend::default());
        mock_inner
            .existing_by_hash
            .lock()
            .unwrap()
            .insert(old_sha1, "mk_reconciled".to_owned());
        let rpc = Arc::new(CountingStageRpc {
            inner: Arc::clone(&mock_inner),
            stage_uploads: AtomicUsize::new(0),
            release_threshold: usize::MAX,
            straggler_gate: Arc::new(SignalGate::new()),
            commit_batch_sizes: Mutex::new(Vec::new()),
        });
        let backend_dyn: Arc<dyn RpcBackend> = Arc::<CountingStageRpc>::clone(&rpc);
        let media_dyn: Arc<dyn MediaDownloader> = Arc::<DistinctPerUrlMedia>::clone(&media);
        let gp_client = Arc::new(
            GPhotosClient::with_backend("auth=mock", backend_dyn).with_retry_sleeps(false),
        );

        crate::support::bind_test_destinations(&settings, &db);
        let stats = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client,
                media: media_dyn,
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..SyncRunOptions::default()
            },
        )
        .unwrap();

        assert_eq!(stats.uploaded, 13);
        assert_eq!(
            rpc.stage_uploads.load(Ordering::Acquire),
            11,
            "neither recovery path should stage the new bytes"
        );
        assert_eq!(mock_inner.committed_items.lock().unwrap().len(), 11);
        let resolved = db.query_photo_detail("u_ap", "norm_7").unwrap().unwrap();
        assert_eq!(resolved.media_key.as_deref(), Some("mk_reconciled"));
        assert_eq!(resolved.dedup_key.as_ref(), Some(&old_key));
        let ap_detail = db.query_photo_detail("u_ap", "ap_mid").unwrap().unwrap();
        assert_eq!(ap_detail.item.status, PhotoStatus::Uploaded.as_str());
        assert_eq!(ap_detail.media_key.as_deref(), Some("mk_preexisting_ap"));
        assert_eq!(db.discovery.count_pending_photos(Some("u_ap")).unwrap(), 0);
    }

    #[test]
    fn consecutive_attach_pending_items_attach_in_one_batch() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("AttachBatchAlb".to_owned(), vec!["u_apb".to_owned()])],
        );
        settings.runtime.download_ceiling = 6;
        settings.runtime.upload_ceiling = 6;
        settings.runtime.ready_pool_mb = 64;
        // Live flush window: the collector waits for consecutive attach-pending
        // items instead of cutting the chunk short on an empty staged queue.
        settings.discovery.wall_page_delay = 3.0;

        db.albums
            .ensure_runtime_album_for_uids("AttachBatchAlb", &["u_apb".to_owned()])
            .unwrap();
        db.albums.set_album_id("AttachBatchAlb", "alb-apb").unwrap();

        let mut post_ids = Vec::new();
        let mut pending = Vec::new();
        let mut posts = Vec::new();
        let mut images = HashMap::new();
        let mut records = Vec::new();
        for i in 0..12_u8 {
            let pid = format!("apb_{i}");
            let jpg = make_patterned_jpeg(200, 200, i.wrapping_mul(7).wrapping_add(3));
            images.insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            images.insert(format!("https://wx1.sinaimg.cn/large/{pid}.jpg"), jpg);

            let post_id = format!("p_apb_{i:02}");
            let mut ph = PendingPhoto::new(&pid, &post_id, None, 1, 1);
            ph.taken_ts = Some(20_000.0 - f64::from(i));
            let mut pr = PostRecord::new(&post_id);
            pr.posted_ts = Some(20_000.0 - f64::from(i));
            pending.push(ph);
            posts.push(pr);
            post_ids.push(post_id.clone());

            let mut rec = w2g_db::records::PhotoRecord::new(&pid, &post_id, PhotoStatus::Pending);
            rec.media_key = Some(format!("mk_apb_{i}"));
            rec.last_error = Some("attach-pending".to_owned());
            records.push(rec);
        }
        db.discovery
            .record_discovery_page("u_apb", &post_ids, &pending, None, true, &posts)
            .unwrap();
        let empty_posts: &[&str] = &[];
        db.photos
            .record_batch_sync(
                "u_apb",
                1,
                empty_posts,
                &records,
                Some("AttachBatchAlb"),
                &[],
            )
            .unwrap();

        let media = Arc::new(DistinctPerUrlMedia {
            images: Mutex::new(images),
            straggler_gate: None,
            straggler_unblocked: AtomicBool::new(false),
        });
        let mock_inner = Arc::new(MockMobileBackend::default());
        let rpc = Arc::new(CountingStageRpc {
            inner: Arc::clone(&mock_inner),
            stage_uploads: AtomicUsize::new(0),
            release_threshold: usize::MAX,
            straggler_gate: Arc::new(SignalGate::new()),
            commit_batch_sizes: Mutex::new(Vec::new()),
        });
        let backend_dyn: Arc<dyn RpcBackend> = Arc::<CountingStageRpc>::clone(&rpc);
        let media_dyn: Arc<dyn MediaDownloader> = Arc::<DistinctPerUrlMedia>::clone(&media);
        let gp_client = Arc::new(
            GPhotosClient::with_backend("auth=mock", backend_dyn).with_retry_sleeps(false),
        );

        crate::support::bind_test_destinations(&settings, &db);
        let stats = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client,
                media: media_dyn,
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..SyncRunOptions::default()
            },
        )
        .unwrap();

        assert_eq!(stats.uploaded, 12);
        assert_eq!(
            rpc.stage_uploads.load(Ordering::Acquire),
            0,
            "attach-pending rows must attach persisted media keys without re-uploading"
        );
        let added = mock_inner.added_to_album.lock().unwrap().clone();
        assert_eq!(added.len(), 1, "expected one attach call, got {added:?}");
        assert_eq!(added[0].0, "alb-apb");
        assert_eq!(added[0].1.len(), 12, "expected all 12 keys in one attach");
        assert_eq!(db.discovery.count_pending_photos(Some("u_apb")).unwrap(), 0);
    }
}
