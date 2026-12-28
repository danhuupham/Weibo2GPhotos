struct SequencedCommitBackend {
    inner: Arc<MockMobileBackend>,
    seq: Arc<std::sync::atomic::AtomicUsize>,
    state: std::sync::Mutex<(usize, usize)>,
    cv: std::sync::Condvar,
}

impl w2g_gphotos::rpc::client::RpcBackend for SequencedCommitBackend {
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
        if self.seq.load(Ordering::SeqCst) >= 1 {
            let mut guard = self.state.lock().unwrap();
            guard.0 += 1;
            guard.1 = guard.1.max(guard.0);
            self.cv.notify_all();
            let (mut guard, _) = self
                .cv
                .wait_timeout_while(guard, Duration::from_secs(2), |s| s.1 < 3)
                .unwrap();
            guard.0 -= 1;
        }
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
        _quality: w2g_gphotos::rpc::protocol::UploadQuality,
    ) -> Result<Vec<Option<String>>, w2g_gphotos::error::RpcError> {
        let call = self.seq.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            Ok(items.iter().map(|_| Some("SHARED_MK".to_owned())).collect())
        } else {
            Ok(items
                .iter()
                .enumerate()
                .map(|(i, _)| Some(format!("FRESH_MK_{i}")))
                .collect())
        }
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
fn replace_identical_items_uses_configured_threads_for_reupload() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Condvar, Mutex};

    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );
    db.albums.set_album_id("Alb", "alb_existing").unwrap();

    let mut old_recs = Vec::new();
    let mut old_posts = Vec::new();
    for i in 0..3 {
        let pid = format!("old_p_{i}");
        let post_id = format!("old_post_{i}");
        old_recs.push(make_uploaded_record(
            &pid,
            &post_id,
            "SHARED_MK",
            &format!("DK_OLD_{i}"),
            None,
            None,
        ));
        old_posts.push(PostRecord::new(&post_id));
    }
    let old_post_ids: Vec<String> = (0..3).map(|i| format!("old_post_{i}")).collect();
    db.photos
        .record_batch_sync("200", 1, &old_post_ids, &old_recs, Some("Alb"), &old_posts)
        .unwrap();

    let inner = Arc::new(MockMobileBackend::default());
    let upload_seq = Arc::new(AtomicUsize::new(0));

    let backend = Arc::new(SequencedCommitBackend {
        inner: Arc::clone(&inner),
        seq: upload_seq,
        state: Mutex::new((0, 0)),
        cv: Condvar::new(),
    });
    let gp = Arc::new(
        w2g_gphotos::rpc::client::GPhotosClient::with_backend(
            "auth=mock",
            Arc::<SequencedCommitBackend>::clone(&backend),
        )
        .with_retry_sleeps(false),
    );

    let mut results = Vec::new();
    let mut seen_posts = Vec::new();
    let mut post_records = Vec::new();
    for i in 0_u8..3 {
        let img = make_patterned_jpeg(160, 200, i + 1);
        let post_id = format!("post_win_{i}");
        let mut c = make_matched_result(
            &post_id,
            &format!("win_p_{i}"),
            &format!("u100-p{post_id}-i01.jpg"),
            img,
            None,
            50.0,
        );
        c.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: format!("old_p_{i}"),
            dedup_key: format!("DK_OLD_{i}"),
            media_key: "SHARED_MK".to_owned(),
        }];
        results.push(c);
        seen_posts.push(post_id.clone());
        post_records.push(PostRecord::new(&post_id));
    }

    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, None);
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &seen_posts,
            results: &results,
            post_records: &post_records,
            threads: 4,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();

    assert_eq!(uploaded, 3);
    let max_reupload_concurrency = backend.state.lock().unwrap().1;
    assert!(
        max_reupload_concurrency >= 3,
        "expected re-upload to run with >= 3 threads, got {max_reupload_concurrency}"
    );
}
