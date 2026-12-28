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
    let worker =
        PostBatchWorker::start_with_options(gp, Arc::clone(&db), Some(stop.clone()), None, 2, None);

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
            abort_for_cb.record_fatal_abort(w2g_sync::error::SyncError::from_gphotos(err.clone()));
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
