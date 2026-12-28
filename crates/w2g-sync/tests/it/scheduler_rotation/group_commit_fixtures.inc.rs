#[derive(Default)]
struct CoalescingRpcMock {
    inner: Arc<MockMobileBackend>,
    check_before_attach: Mutex<Option<(Arc<w2g_db::SyncDatabase>, usize)>>,
    trash_during_commit: Mutex<Option<Arc<w2g_db::SyncDatabase>>>,
    commit_uploads_sizes: Mutex<Vec<usize>>,
    created_with_keys: Mutex<Vec<(String, Vec<String>)>>,
    listed_albums: Mutex<Vec<w2g_gphotos::rpc::protocol::AlbumItem>>,
    auth_expire_on_commit: bool,
    auth_expire_on_attach_album: Option<String>,
    wait_for_attach_album_before_fail: Option<String>,
    attached_albums: Mutex<HashSet<String>>,
    attach_cv: std::sync::Condvar,
    auth_expire_on_create: std::sync::atomic::AtomicBool,
}

impl CoalescingRpcMock {
    fn new(auth_expire_on_commit: bool) -> Arc<Self> {
        Arc::new(Self {
            auth_expire_on_commit,
            ..Self::default()
        })
    }

    fn new_with_attach_auth_fail(album_id: &str) -> Arc<Self> {
        Arc::new(Self {
            auth_expire_on_attach_album: Some(album_id.to_owned()),
            ..Self::default()
        })
    }

    fn new_with_attach_auth_fail_after(fail_album_id: &str, wait_album_id: &str) -> Arc<Self> {
        Arc::new(Self {
            auth_expire_on_attach_album: Some(fail_album_id.to_owned()),
            wait_for_attach_album_before_fail: Some(wait_album_id.to_owned()),
            ..Self::default()
        })
    }

    fn trash_unconfirmed_upload(&self) {
        let db = self.trash_during_commit.lock().unwrap().take();
        if let Some(db) = db {
            let row = db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
            assert_eq!(row.media_key, None);
            trash_sibling(&db, row.dedup_key.unwrap());
        }
    }

    fn assert_checkpoints_before_attach(&self) {
        let check = self.check_before_attach.lock().unwrap().take();
        let Some((db, albums)) = check else { return };
        for i in 0..albums {
            for j in 0..3 {
                let row = db
                    .query_photo_detail(&format!("u{i}"), &format!("pid_{i}_{j}"))
                    .unwrap()
                    .unwrap();
                assert_eq!(row.item.status, "pending");
                assert!(row.media_key.is_some() && row.dedup_key.is_some());
            }
        }
    }
}

impl w2g_gphotos::rpc::client::RpcBackend for CoalescingRpcMock {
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
        self.commit_uploads_sizes.lock().unwrap().push(items.len());
        if self.auth_expire_on_commit {
            return Err(w2g_gphotos::error::RpcError::GoogleAuthExpired {
                message: "expired".to_owned(),
                status_code: Some(401),
            });
        }
        let keys = self.inner.commit_uploads(items, quality)?;
        self.trash_unconfirmed_upload();
        Ok(keys)
    }

    fn create_album(
        &self,
        album_name: &str,
        media_keys: &[String],
    ) -> Result<String, w2g_gphotos::error::RpcError> {
        self.created_with_keys
            .lock()
            .unwrap()
            .push((album_name.to_owned(), media_keys.to_vec()));
        if self.auth_expire_on_create.load(Ordering::SeqCst) {
            return Err(w2g_gphotos::error::RpcError::GoogleAuthExpired {
                message: "expired during album create".to_owned(),
                status_code: Some(401),
            });
        }
        self.inner.create_album(album_name, media_keys)
    }

    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), w2g_gphotos::error::RpcError> {
        // Observe the crash boundary inside the first RPC, before any error handler can run.
        self.assert_checkpoints_before_attach();
        if self
            .auth_expire_on_attach_album
            .as_deref()
            .is_some_and(|target| target == album_media_key)
        {
            if let Some(wait_target) = self.wait_for_attach_album_before_fail.as_deref() {
                let guard = self.attached_albums.lock().unwrap();
                let _ = self
                    .attach_cv
                    .wait_timeout_while(guard, Duration::from_secs(2), |seen| {
                        !seen.contains(wait_target)
                    });
            }
            return Err(w2g_gphotos::error::RpcError::GoogleAuthExpired {
                message: "expired during attach".to_owned(),
                status_code: Some(401),
            });
        }
        let res = self.inner.add_media_to_album(album_media_key, media_keys);
        if res.is_ok() {
            self.attached_albums
                .lock()
                .unwrap()
                .insert(album_media_key.to_owned());
            self.attach_cv.notify_all();
        }
        res
    }

    fn get_library_state(
        &self,
        sync_token: &str,
    ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
        let mut page = self.inner.get_library_state(sync_token)?;
        page.albums.clone_from(&self.listed_albums.lock().unwrap());
        Ok(page)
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

    fn get_collection_page(
        &self,
        album_id: &str,
        page_token: &str,
    ) -> Result<serde_json::Value, w2g_gphotos::error::RpcError> {
        self.inner.get_collection_page(album_id, page_token)
    }

    fn remove_items_from_album(&self, ids: &[String]) -> Result<(), w2g_gphotos::error::RpcError> {
        self.inner.remove_items_from_album(ids)
    }
}

fn build_four_album_batches(
    db: &w2g_db::SyncDatabase,
    initial_albums: &mut [AlbumRunState],
) -> (Vec<w2g_sync::scheduler::state::PreparedBatch>, usize) {
    use w2g_sync::scheduler::state::PreparedBatch;

    let mut batches = Vec::new();
    let mut total_weight = 0usize;
    for (alb_idx, st) in initial_albums.iter_mut().enumerate() {
        let uid = format!("u{alb_idx}");
        let post_id = format!("post_{alb_idx}");
        let mut pending = Vec::new();
        let mut results = Vec::new();
        for j in 0..3 {
            let pid = format!("pid_{alb_idx}_{j}");
            let mut ph = PendingPhoto::new(&pid, &post_id, None, j, 3);
            ph.taken_ts = Some(1_796_200_000.0 + f64::from(j));
            pending.push(ph);

            let img = make_patterned_jpeg(120, 120, (alb_idx * 20 + j as usize) as u8);
            let fname = format!("{uid}-p{post_id}-i{j:02}.jpg");
            let mut mr = make_matched_result(&post_id, &pid, &fname, img, None, 60.0);
            mr.cand = mr.cand.with_uid(&uid, 0);
            results.push(mr);
        }
        db.discovery
            .add_pending(
                &uid,
                std::slice::from_ref(&post_id),
                &pending,
                &[PostRecord::new(&post_id)],
            )
            .unwrap();

        st.in_flight_batches = 1;
        st.in_flight_posts.insert((uid.clone(), post_id.clone()));
        st.attempted_posts.insert((uid.clone(), post_id.clone()));
        st.batch_num = 1;
        total_weight += 3;

        batches.push(PreparedBatch {
            album_idx: alb_idx,
            album_num: st.album_num,
            album_name: st.album_name.clone(),
            uids: vec![uid.clone()],
            batch_num: 1,
            posts: vec![(uid, post_id)],
            results,
            reservations: Vec::new(),
            stats_delta: SyncStats {
                matched: 3,
                ..SyncStats::default()
            },
            staged: None,
            hash_index: None,
            candidates_len: 3,
            permit_weight: 3,
        });
    }
    (batches, total_weight)
}

fn setup_four_album_group(
    dir: &Path,
    auth_expire_on_commit: bool,
) -> (
    Arc<SyncRunContext>,
    Arc<PostBatchWorker>,
    Arc<CoalescingRpcMock>,
    w2g_sync::scheduler::state::PreparedGroup,
) {
    use w2g_sync::scheduler::state::PreparedGroup;

    let albums_cfg: Vec<(String, Vec<String>)> = (0..4)
        .map(|i| (format!("Alb{i}"), vec![format!("u{i}")]))
        .collect();
    let (mut settings, db) = temp_settings_and_db(dir, albums_cfg.clone());
    settings.pipeline_depth = 3;
    settings.photos_per_batch = 55;

    let mut album_nums = HashMap::new();
    for (name, uids) in &albums_cfg {
        let num = db.albums.ensure_runtime_album_for_uids(name, uids).unwrap();
        album_nums.insert(name.clone(), num);
    }

    let backend = CoalescingRpcMock::new(auth_expire_on_commit);
    let gp_client = Arc::new(
        w2g_gphotos::rpc::client::GPhotosClient::with_backend(
            "auth=mock",
            Arc::<CoalescingRpcMock>::clone(&backend),
        )
        .with_retry_sleeps(false),
    );
    let shutdown = Arc::new(GracefulShutdown::new());
    let abort = Arc::new(RunAbort::new(shutdown));
    let post_batch = Arc::new(PostBatchWorker::start(
        Arc::clone(&gp_client),
        Arc::clone(&db),
        None,
    ));
    let default_filters = AlbumFilters::from_settings(&settings);
    let (mut initial_albums, initial_discovery) = build_initial_album_and_discovery_states(
        &db,
        &albums_cfg,
        &album_nums,
        &default_filters,
        &AlbumProfileFilters::default(),
    );

    let (batches, _total_weight) = build_four_album_batches(&db, &mut initial_albums);

    let ctx = Arc::new(SyncRunContext::new(SyncRunContextInit {
        db,
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters,
        profile_filters: AlbumProfileFilters::default(),
        abort,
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
    (
        ctx,
        post_batch,
        backend,
        PreparedGroup {
            batches,
            staged: None,
            single_prep: None,
        },
    )
}
