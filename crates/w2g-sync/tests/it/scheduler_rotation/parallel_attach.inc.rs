struct ParallelAttachMock {
    inner: Arc<CoalescingRpcMock>,
    state: Mutex<(usize, usize)>,
    cv: std::sync::Condvar,
}

impl w2g_gphotos::rpc::client::RpcBackend for ParallelAttachMock {
    fn find_remote_media_by_hash(
        &self,
        sha1_hash: &[u8],
    ) -> Result<Option<String>, w2g_gphotos::error::RpcError> {
        self.inner.find_remote_media_by_hash(sha1_hash)
    }

    fn upload_file(
        &self,
        data: &[u8],
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<w2g_gphotos::rpc::protocol::ScottyTicket, w2g_gphotos::error::RpcError> {
        self.inner.upload_file(data, sha_hash_b64, file_size)
    }

    fn commit_upload(
        &self,
        item: &w2g_gphotos::rpc::protocol::CommitItem,
        quality: w2g_gphotos::rpc::protocol::UploadQuality,
    ) -> Result<String, w2g_gphotos::error::RpcError> {
        self.inner.commit_upload(item, quality)
    }

    fn commit_uploads(
        &self,
        items: &[w2g_gphotos::rpc::protocol::CommitItem],
        quality: w2g_gphotos::rpc::protocol::UploadQuality,
    ) -> Result<Vec<Option<String>>, w2g_gphotos::error::RpcError> {
        self.inner.commit_uploads(items, quality)
    }

    fn create_album(
        &self,
        album_name: &str,
        media_keys: &[String],
    ) -> Result<String, w2g_gphotos::error::RpcError> {
        self.inner.create_album(album_name, media_keys)
    }

    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), w2g_gphotos::error::RpcError> {
        let mut guard = self.state.lock().unwrap();
        guard.0 += 1;
        guard.1 = guard.1.max(guard.0);
        self.cv.notify_all();
        let (mut guard, _) = self
            .cv
            .wait_timeout_while(guard, Duration::from_secs(2), |s| s.1 < 2)
            .unwrap();
        guard.0 -= 1;
        drop(guard);
        self.inner.add_media_to_album(album_media_key, media_keys)
    }

    fn get_library_state(
        &self,
        sync_token: &str,
    ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
        self.inner.get_library_state(sync_token)
    }

    fn get_library_page_init(
        &self,
        resume_token: &str,
    ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
        self.inner.get_library_page_init(resume_token)
    }

    fn set_item_caption(
        &self,
        dedup_key: &str,
        caption: &str,
    ) -> Result<(), w2g_gphotos::error::RpcError> {
        self.inner.set_item_caption(dedup_key, caption)
    }

    fn set_favorite(
        &self,
        dedup_key: &str,
        is_favorite: bool,
    ) -> Result<(), w2g_gphotos::error::RpcError> {
        self.inner.set_favorite(dedup_key, is_favorite)
    }

    fn set_favorites(
        &self,
        dedup_keys: &[String],
        is_favorite: bool,
    ) -> Result<(), w2g_gphotos::error::RpcError> {
        self.inner.set_favorites(dedup_keys, is_favorite)
    }

    fn move_remote_media_to_trash(
        &self,
        dedup_keys: &[String],
    ) -> Result<(), w2g_gphotos::error::RpcError> {
        self.inner.move_remote_media_to_trash(dedup_keys)
    }
}

#[test]
fn commit_prepared_group_attaches_existing_albums_concurrently() {
    use std::sync::Condvar;
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (ctx_orig, post_batch, inner_backend, group) = setup_four_album_group(dir.path(), false);
    for i in 0..4 {
        ctx_orig
            .db
            .albums
            .set_album_id(&format!("Alb{i}"), &format!("existing_{i}"))
            .unwrap();
    }
    let parallel_backend = Arc::new(ParallelAttachMock {
        inner: Arc::clone(&inner_backend),
        state: Mutex::new((0, 0)),
        cv: Condvar::new(),
    });
    let gp_client = Arc::new(
        w2g_gphotos::rpc::client::GPhotosClient::with_backend(
            "auth=mock",
            Arc::<ParallelAttachMock>::clone(&parallel_backend),
        )
        .with_retry_sleeps(false),
    );
    let albums_cfg: Vec<(String, Vec<String>)> = (0..4)
        .map(|i| (format!("Alb{i}"), vec![format!("u{i}")]))
        .collect();
    let album_nums: HashMap<String, u32> = albums_cfg
        .iter()
        .map(|(n, _)| {
            (
                n.clone(),
                ctx_orig.db.albums.album_num_for_name(n).unwrap().unwrap(),
            )
        })
        .collect();
    let (mut initial_albums, initial_discovery) = build_initial_album_and_discovery_states(
        &ctx_orig.db,
        &albums_cfg,
        &album_nums,
        &ctx_orig.default_filters,
        &AlbumProfileFilters::default(),
    );
    for (i, b) in group.batches.iter().enumerate() {
        initial_albums[i].in_flight_batches = 1;
        for p in &b.posts {
            initial_albums[i].in_flight_posts.insert(p.clone());
        }
    }
    let ctx = Arc::new(SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&ctx_orig.db),
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: ctx_orig.default_filters.clone(),
        profile_filters: AlbumProfileFilters::default(),
        abort: Arc::new(RunAbort::new(Arc::new(GracefulShutdown::new()))),
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::default(),
        activity: RunActivity::default(),
        max_wall_pages: None,
        scoped_run: false,
        feed_discovery: FeedDiscoveryConfig::default(),
        force_upload: true,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 3,
        run_id: None,
        started_at: Instant::now(),
        initial_albums,
        initial_discovery,
    }));

    commit_prepared_group(&ctx, group).unwrap();

    let max_concurrent = parallel_backend.state.lock().unwrap().1;
    assert!(
        max_concurrent >= 2,
        "expected concurrent album attaches >= 2, got {max_concurrent}"
    );
    assert_eq!(
        inner_backend
            .commit_uploads_sizes
            .lock()
            .unwrap()
            .as_slice(),
        &[12]
    );
    assert!(inner_backend.created_with_keys.lock().unwrap().is_empty());
    assert_eq!(inner_backend.inner.added_to_album.lock().unwrap().len(), 4);
    assert_eq!(ctx.snapshot_stats().uploaded, 12);
    assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 0);
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
        }
    });
    post_batch.close(Duration::from_secs(2));
}
