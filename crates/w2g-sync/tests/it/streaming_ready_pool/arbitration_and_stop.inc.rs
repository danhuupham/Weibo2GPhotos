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
    let base_img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 320, |x, y| {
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

    fn commit_upload(&self, item: &CommitItem, quality: UploadQuality) -> Result<String, RpcError> {
        self.inner.commit_upload(item, quality)
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        self.inner.commit_uploads(items, quality)
    }

    fn create_album(&self, album_name: &str, media_keys: &[String]) -> Result<String, RpcError> {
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
