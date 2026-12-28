// ---- Split single-batch path (Phase A worker RPC + settler finish) ----

use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::backend::RpcBackend;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
use w2g_sync::scheduler::commit_group::commit_prepared_group;
use w2g_sync::scheduler::state::PreparedGroup;

struct CommitTriggerRpc {
    inner: Arc<MockMobileBackend>,
    shutdown: Arc<GracefulShutdown>,
    force: bool,
}

impl CommitTriggerRpc {
    fn fire(&self) {
        if self.force {
            self.shutdown.force_event.set();
        } else {
            self.shutdown.request_stop("test graceful stop");
        }
    }
}

impl RpcBackend for CommitTriggerRpc {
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
        let res = self.inner.commit_upload(item, quality);
        if res.is_ok() {
            self.fire();
        }
        res
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        let res = self.inner.commit_uploads(items, quality);
        if res.is_ok() {
            self.fire();
        }
        res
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
        self.inner.move_remote_media_to_trash(dedup_keys)
    }
}

fn make_split_ctx(
    dir: &std::path::Path,
    gp_client: Arc<GPhotosClient>,
    shutdown: &Arc<GracefulShutdown>,
    album: &str,
) -> (
    SyncRunContext,
    Arc<w2g_db::core::SyncDatabase>,
    Arc<PostBatchWorker>,
    u32,
) {
    let (settings, db) =
        temp_settings_and_db(dir, vec![(album.to_owned(), vec!["100".to_owned()])]);
    let run_id = db.runs.start_sync_run(Some("sync")).unwrap();
    let filters = AlbumFilters::from_settings(&settings);
    let album_num = db
        .albums
        .ensure_runtime_album_for_uids(album, &["100".to_owned()])
        .unwrap();
    let state = AlbumRunState {
        album_num,
        album_name: album.to_owned(),
        uids: vec!["100".to_owned()],
        filters: filters.clone(),
        in_flight_batches: 1,
        in_flight_posts: HashSet::from([("100".to_owned(), "post_split".to_owned())]),
        attempted_posts: HashSet::from([("100".to_owned(), "post_split".to_owned())]),
        uploaded_count_cached: 0,
        batch_num: 1,
        stats: SyncStats::default(),
        per_uid_stats: HashMap::new(),
        active: true,
        hash_index: None,
    };
    let post_batch = Arc::new(PostBatchWorker::start(
        Arc::clone(&gp_client),
        Arc::clone(&db),
        Some(shutdown.stop_event.clone()),
    ));
    let ctx = SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&db),
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: filters,
        profile_filters: AlbumProfileFilters::default(),
        abort: Arc::new(RunAbort::new(Arc::clone(shutdown))),
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::new(),
        activity: RunActivity::new(),
        max_wall_pages: None,
        scoped_run: false,
        feed_discovery: FeedDiscoveryConfig::default(),
        force_upload: true,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 1,
        run_id: Some(run_id),
        started_at: Instant::now(),
        initial_albums: vec![state],
        initial_discovery: Vec::new(),
    });
    (ctx, db, post_batch, album_num)
}

fn split_test_batch(
    album_num: u32,
    pid: &str,
    post: &str,
    filename: &str,
    album: &str,
) -> PreparedBatch {
    let mut matched = make_matched_result(
        post,
        pid,
        filename,
        make_patterned_jpeg(160, 160, 7),
        None,
        60.0,
    );
    matched.cand = matched.cand.with_uid("100", 0);
    PreparedBatch {
        album_idx: 0,
        album_num,
        album_name: album.to_owned(),
        uids: vec!["100".to_owned()],
        batch_num: 1,
        posts: vec![("100".to_owned(), post.to_owned())],
        results: vec![matched],
        reservations: Vec::new(),
        stats_delta: SyncStats {
            matched: 1,
            bytes_downloaded: 1234,
            ..SyncStats::default()
        },
        staged: None,
        hash_index: None,
        candidates_len: 1,
        permit_weight: 0,
    }
}

fn trigger_client(
    backend: Arc<MockMobileBackend>,
    shutdown: &Arc<GracefulShutdown>,
    force: bool,
) -> Arc<GPhotosClient> {
    let rpc: Arc<dyn RpcBackend> = Arc::new(CommitTriggerRpc {
        inner: backend,
        shutdown: Arc::clone(shutdown),
        force,
    });
    Arc::new(GPhotosClient::with_backend("auth=mock", rpc).with_retry_sleeps(false))
}

#[test]
fn split_single_batch_commits_and_persists_uploaded() {
    let dir = TempDir::new().unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let shutdown = Arc::new(GracefulShutdown::new());
    let (ctx, db, post_batch, album_num) = make_split_ctx(dir.path(), gp, &shutdown, "AlbHappy");
    let batch = split_test_batch(
        album_num,
        "pid_split",
        "post_split",
        "u100-ppost_split-i01.jpg",
        "AlbHappy",
    );
    commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
    assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
    let done = db.query_photo_detail("100", "pid_split").unwrap().unwrap();
    assert_eq!(done.item.status, "uploaded");
    post_batch.close(Duration::from_secs(5));
}

#[test]
fn split_single_batch_force_stop_persists_attach_pending_keys() {
    let dir = TempDir::new().unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    let shutdown = Arc::new(GracefulShutdown::new());
    let gp = trigger_client(Arc::clone(&backend), &shutdown, true);
    let (ctx, db, post_batch, album_num) = make_split_ctx(dir.path(), gp, &shutdown, "AlbForce");
    let batch = split_test_batch(
        album_num,
        "pid_force",
        "post_split",
        "u100-ppost_split-i01.jpg",
        "AlbForce",
    );
    commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
    assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
    let saved = db.query_photo_detail("100", "pid_force").unwrap().unwrap();
    assert_eq!(saved.item.status, "pending");
    assert_eq!(saved.item.attempts, 0);
    assert!(
        saved.media_key.is_some(),
        "committed key must survive force stop: {saved:?}"
    );
    assert!(saved.item.last_error.is_some());
    post_batch.close(Duration::from_secs(5));
}

#[test]
fn split_single_batch_graceful_stop_settles_uploaded() {
    let dir = TempDir::new().unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    let shutdown = Arc::new(GracefulShutdown::new());
    let gp = trigger_client(Arc::clone(&backend), &shutdown, false);
    let (ctx, db, post_batch, album_num) = make_split_ctx(dir.path(), gp, &shutdown, "AlbGrace");
    let batch = split_test_batch(
        album_num,
        "pid_grace",
        "post_split",
        "u100-ppost_split-i01.jpg",
        "AlbGrace",
    );
    commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
    assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
    let done = db.query_photo_detail("100", "pid_grace").unwrap().unwrap();
    assert_eq!(done.item.status, "uploaded");
    post_batch.close(Duration::from_secs(5));
}

#[test]
fn split_single_batch_reuses_staged_tickets_without_reupload() {
    use w2g_gphotos::rpc::client::StagedUpload;
    use w2g_gphotos::uploader::StagedBatch;

    let dir = TempDir::new().unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    backend
        .upload_results
        .lock()
        .unwrap()
        .push(Err(RpcError::Other(
            "must not re-upload staged item".to_owned(),
        )));
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let shutdown = Arc::new(GracefulShutdown::new());
    let (ctx, db, post_batch, album_num) = make_split_ctx(dir.path(), gp, &shutdown, "AlbStaged");
    let mut batch = split_test_batch(
        album_num,
        "pid_staged",
        "post_split",
        "u100-ppost_split-i01.jpg",
        "AlbStaged",
    );
    batch.results[0].sha1 = Some(b"hash-staged".to_vec());
    batch.staged = Some(StagedBatch {
        staged: StagedUpload {
            uploaded_items: HashMap::new(),
            staged_commits: vec![CommitItem {
                ticket: ScottyTicket::default(),
                file_name: "u100-ppost_split-i01.jpg".to_owned(),
                sha1_hash: b"hash-staged".to_vec(),
                upload_timestamp: None,
                caption: None,
            }],
            item_errors: HashMap::new(),
        },
        started_at: Instant::now(),
    });
    commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
    assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
    assert_eq!(backend.upload_results.lock().unwrap().len(), 1);
    let done = db.query_photo_detail("100", "pid_staged").unwrap().unwrap();
    assert_eq!(done.item.status, "uploaded");
    post_batch.close(Duration::from_secs(5));
}

#[test]
fn split_single_batch_rpc_failure_finalizes_failed() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;
    use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;

    let dir = TempDir::new().unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    backend
        .auth_expire_on_attach_from_call
        .store(1, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let shutdown = Arc::new(GracefulShutdown::new());
    let (ctx, db, post_batch, album_num) = make_split_ctx(dir.path(), gp, &shutdown, "AlbFail");
    // Seed an attach-pending row so the worker takes the recovered-attach
    // branch, whose attach failure propagates as Err (per-item upload
    // errors are swallowed into UploadResult instead).
    let mut seed = PhotoRecord::new("pid_rpcfail", "post_split", PhotoStatus::Pending);
    seed.media_key = Some("mk-existing".to_owned());
    seed.dedup_key = Some(sha1_bytes_to_dedup_key(b"hash-rpcfail"));
    seed.last_error = Some(w2g_core::constants::ATTACH_PENDING_ERROR.to_owned());
    db.photos
        .record_batch_sync(
            "100",
            i64::from(album_num),
            &["post_split".to_owned()],
            &[seed],
            Some("AlbFail"),
            &[PostRecord::new("post_split")],
        )
        .unwrap();
    let mut batch = split_test_batch(
        album_num,
        "pid_rpcfail",
        "post_split",
        "u100-ppost_split-i01.jpg",
        "AlbFail",
    );
    batch.results[0].sha1 = Some(b"hash-rpcfail".to_vec());
    db.albums.set_album_id("AlbFail", "existing-alb").unwrap();
    let res = commit_prepared_group(&ctx, PreparedGroup::single(batch));
    assert!(res.is_err(), "worker RPC failure must surface: {res:?}");
    let saved = db
        .query_photo_detail("100", "pid_rpcfail")
        .unwrap()
        .unwrap();
    assert_eq!(saved.item.status, "pending");
    assert_eq!(saved.media_key.as_deref(), Some("mk-existing"));
    let (in_flight_batches, posts_empty) = ctx.with_album_states(|albums| {
        (
            albums[0].in_flight_batches,
            albums[0].in_flight_posts.is_empty(),
        )
    });
    assert_eq!(in_flight_batches, 0);
    assert!(posts_empty);
    post_batch.close(Duration::from_secs(5));
}
