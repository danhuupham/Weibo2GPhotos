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
    let mut ap_rec = w2g_db::records::PhotoRecord::new("ap_mid", "p_ap_06", PhotoStatus::Pending);
    ap_rec.media_key = Some("mk_preexisting_ap".to_owned());
    ap_rec.last_error = Some("network timeout during later retry".to_owned());
    let old_sha1 = w2g_gphotos::dedup::calculate_sha1_hash(b"previous CDN bytes").0;
    let old_key = w2g_gphotos::dedup::sha1_bytes_to_dedup_key(&old_sha1);
    let mut intent = w2g_db::records::PhotoRecord::new("norm_7", "p_ap_07", PhotoStatus::Pending);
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
