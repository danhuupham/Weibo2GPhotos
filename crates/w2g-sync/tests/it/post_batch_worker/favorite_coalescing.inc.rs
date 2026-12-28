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
    let gp =
        Arc::new(GPhotosClient::with_backend("auth=mock", rpc_backend).with_retry_sleeps(false));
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
