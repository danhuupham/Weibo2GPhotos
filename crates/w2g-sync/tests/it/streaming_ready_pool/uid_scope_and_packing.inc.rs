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

#[test]
fn long_photo_streaming_persists_original_verdict_and_dimensions() {
    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Mock strip album".to_owned(), vec!["100".to_owned()])],
    );
    crate::support::bind_test_destinations(&settings, &db);
    let pid = "mockstrip";
    db.discovery
        .add_pending(
            "100",
            &["post"],
            &[PendingPhoto::new(pid, "post", None, 1, 1)],
            &[PostRecord::new("post")],
        )
        .unwrap();
    let media = Arc::new(MockMedia::default());
    let preview = format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg");
    let original = format!("https://wx1.sinaimg.cn/large/{pid}.jpg");
    media
        .previews
        .lock()
        .unwrap()
        .insert(preview.clone(), make_test_jpeg(40, 200, 1, 2, 3));
    media.originals.lock().unwrap().insert(
        original.clone(),
        Ok(Some(make_test_jpeg(160, 800, 1, 2, 3))),
    );
    let face = MockFaceAnalyzer::default();
    face.verdict_by_width
        .lock()
        .unwrap()
        .insert(40, FaceVerdict::NoFace);
    let stats = run_sync_with_deps_options(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo: Arc::new(MockWeibo::default()),
            gp_client: MockMobileBackend::client(Arc::new(MockMobileBackend::default())),
            media: Arc::<MockMedia>::clone(&media),
            face_filter: Some(Arc::new(face)),
            shutdown: Arc::new(GracefulShutdown::new()),
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        SyncRunOptions {
            skip_discovery: true,
            skip_startup_metadata: true,
            ..SyncRunOptions::default()
        },
    )
    .unwrap();
    assert_eq!((stats.uploaded, stats.no_face), (1, 0));
    assert_eq!(
        media.fetched_urls.lock().unwrap().as_slice(),
        [preview, original]
    );
    let record = db.query_photo_detail("100", pid).unwrap().unwrap();
    assert_eq!(
        (record.item.width, record.item.height),
        (Some(160), Some(800))
    );
    assert_eq!(record.item.status, PhotoStatus::Uploaded.as_str());
}

#[test]
fn long_photo_streaming_square_preview_cannot_hide_original_multiface() {
    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Mock strip album".to_owned(), vec!["100".to_owned()])],
    );
    crate::support::bind_test_destinations(&settings, &db);
    let pid = "mockstrip";
    db.discovery
        .add_pending(
            "100",
            &["post"],
            &[PendingPhoto::new(pid, "post", None, 1, 1)],
            &[PostRecord::new("post")],
        )
        .unwrap();
    let media = Arc::new(MockMedia::default());
    let preview = format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg");
    let original = format!("https://wx1.sinaimg.cn/large/{pid}.jpg");
    media
        .previews
        .lock()
        .unwrap()
        .insert(preview.clone(), make_test_jpeg(40, 40, 1, 2, 3));
    media.originals.lock().unwrap().insert(
        original.clone(),
        Ok(Some(make_test_jpeg(160, 800, 1, 2, 3))),
    );
    let face = MockFaceAnalyzer::default();
    face.verdict_by_width
        .lock()
        .unwrap()
        .insert(160, FaceVerdict::MultiFace);
    let stats = run_sync_with_deps_options(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo: Arc::new(MockWeibo::default()),
            gp_client: MockMobileBackend::client(Arc::new(MockMobileBackend::default())),
            media: Arc::<MockMedia>::clone(&media),
            face_filter: Some(Arc::new(face)),
            shutdown: Arc::new(GracefulShutdown::new()),
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        SyncRunOptions {
            skip_discovery: true,
            skip_startup_metadata: true,
            ..SyncRunOptions::default()
        },
    )
    .unwrap();
    assert_eq!((stats.uploaded, stats.multi_face), (0, 1));
    assert_eq!(
        media.fetched_urls.lock().unwrap().as_slice(),
        [preview, original]
    );
    let record = db.query_photo_detail("100", pid).unwrap().unwrap();
    assert_eq!(
        (record.item.width, record.item.height),
        (Some(160), Some(800))
    );
    assert_eq!(record.item.status, PhotoStatus::MultiFace.as_str());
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

    fn commit_upload(&self, item: &CommitItem, quality: UploadQuality) -> Result<String, RpcError> {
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
    let gp_client =
        Arc::new(GPhotosClient::with_backend("auth=mock", backend_dyn).with_retry_sleeps(false));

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
