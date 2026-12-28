#[test]
fn permanent_image_errors_commit_as_failed_while_transient_stay_pending() {
    use std::sync::Arc;

    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::records::{PendingPhoto, PostRecord};
    use w2g_sync::ports::{MediaDownloader, WeiboClientOps};
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};
    use w2g_weibo::cdn::MediaFetchError;

    use crate::support::{MockRpcBackend, MockWeibo, make_patterned_jpeg};

    let dir = TempDir::new().unwrap();
    let albums = vec![("AlbFail".to_owned(), vec!["u_fail".to_owned()])];
    let (settings, db) = temp_settings_and_db(dir.path(), albums);
    db.albums
        .ensure_runtime_album_for_uids("AlbFail", &[String::from("u_fail")])
        .unwrap();

    let mut post = PostRecord::new("p_mix");
    post.posted_ts = Some(1_796_200_000.0);
    db.discovery
        .add_pending(
            "u_fail",
            &["p_mix"],
            &[
                PendingPhoto::new("pid_404", "p_mix", None, 1, 4),
                PendingPhoto::new("pid_big", "p_mix", None, 2, 4),
                PendingPhoto::new("pid_bad_bytes", "p_mix", None, 3, 4),
                PendingPhoto::new("pid_500", "p_mix", None, 4, 4),
            ],
            &[post],
        )
        .unwrap();

    let media: Arc<MockMedia> = Arc::new(MockMedia::default());
    for pid in ["pid_404", "pid_big", "pid_bad_bytes", "pid_500"] {
        media.previews.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
            make_patterned_jpeg(160, 160, 7),
        );
    }
    let mut orig = media.originals.lock().unwrap();
    orig.insert(
        "https://wx1.sinaimg.cn/large/pid_404.jpg".to_owned(),
        Err(MediaFetchError::Network {
            message: "HTTP 404".to_owned(),
            status_code: Some(404),
            retry_after_secs: None,
            source: None,
        }),
    );
    orig.insert(
        "https://wx1.sinaimg.cn/large/pid_big.jpg".to_owned(),
        Ok(None),
    );
    orig.insert(
        "https://wx1.sinaimg.cn/large/pid_bad_bytes.jpg".to_owned(),
        Ok(Some(b"not-an-image".to_vec())),
    );
    orig.insert(
        "https://wx1.sinaimg.cn/large/pid_500.jpg".to_owned(),
        Err(MediaFetchError::Network {
            message: "HTTP 500".to_owned(),
            status_code: Some(500),
            retry_after_secs: None,
            source: None,
        }),
    );
    drop(orig);

    let weibo: Arc<dyn WeiboClientOps> = Arc::new(MockWeibo::default());
    let backend = Arc::new(MockRpcBackend::default());
    let gp_client = MockRpcBackend::client(Arc::clone(&backend));
    let face_filter = Arc::new(MockFaceAnalyzer::default());
    let shutdown = Arc::new(GracefulShutdown::new());
    let media_dl: Arc<dyn MediaDownloader> = media;

    crate::support::bind_test_destinations(&settings, &db);
    let stats = run_sync_with_deps_options(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo,
            gp_client,
            media: media_dl,
            face_filter: Some(face_filter),
            shutdown,
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        true,
        SyncRunOptions {
            origin: w2g_sync::run_plan::PlanOrigin::Cli,
            trigger_name: None,
            skip_discovery: true,
            skip_startup_metadata: true,
            pending_attempts_by_uid: None,
            on_bridge_ready: None,
            face_filter_override: None,
        },
    )
    .unwrap();

    assert_eq!(stats.uploaded, 0);
    assert!(stats.failed >= 4);
    assert_eq!(
        db.discovery.count_pending_photos(Some("u_fail")).unwrap(),
        1
    );

    for pid in ["pid_404", "pid_big", "pid_bad_bytes"] {
        let detail = db.query_photo_detail("u_fail", pid).unwrap().unwrap().item;
        assert_eq!(detail.status, PhotoStatus::Failed.as_str(), "pid={pid}");
        assert_eq!(detail.attempts, 1, "pid={pid}");
    }
    let transient = db
        .query_photo_detail("u_fail", "pid_500")
        .unwrap()
        .unwrap()
        .item;
    assert_eq!(transient.status, PhotoStatus::Pending.as_str());
    assert_eq!(transient.attempts, 1);
}

#[test]
fn watch_retries_transient_failure_once_per_poll_and_leaves_other_work_alone() {
    use std::sync::Arc;

    use crate::support::{MockRpcBackend, make_patterned_jpeg};
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::{PendingAttemptsByUid, PendingPhoto, PostRecord};
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

    let dir = TempDir::new().unwrap();
    let albums = vec![("AlbWatch".to_owned(), vec!["u_watch".to_owned()])];
    let (settings, db) = temp_settings_and_db(dir.path(), albums);
    db.albums
        .ensure_runtime_album_for_uids("AlbWatch", &["u_watch".to_owned()])
        .unwrap();
    db.discovery
        .add_pending(
            "u_watch",
            &["p_mix"],
            &[
                PendingPhoto::new("retry", "p_mix", None, 1, 2),
                PendingPhoto::new("gone", "p_mix", None, 2, 2),
            ],
            &[PostRecord::new("p_mix")],
        )
        .unwrap();

    let media = Arc::new(MockMedia::default());
    let jpg = make_patterned_jpeg(200, 200, 15);
    for (pid, status) in [("retry", 503), ("gone", 404)] {
        media.previews.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
            jpg.clone(),
        );
        media.originals.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
            Err(MediaFetchError::Network {
                message: format!("HTTP {status}"),
                status_code: Some(status),
                retry_after_secs: None,
                source: None,
            }),
        );
    }

    let drain = |fresh_posts| {
        crate::support::bind_test_destinations(&settings, &db);
        run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client: MockRpcBackend::client(Arc::new(MockRpcBackend::default())),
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
                origin: w2g_sync::run_plan::PlanOrigin::Watch,
                trigger_name: Some("watch"),
                skip_discovery: true,
                skip_startup_metadata: true,
                pending_attempts_by_uid: Some(PendingAttemptsByUid::from([(
                    "u_watch".to_owned(),
                    w2g_db::PendingAttempts {
                        max_attempts: 3,
                        fresh_posts,
                    },
                )])),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let photo = |pid| db.query_photo_detail("u_watch", pid).unwrap().unwrap().item;

    assert_eq!(drain(["p_mix".to_owned()].into()).uploaded, 0);
    assert_eq!(photo("retry").attempts, 1);
    assert_eq!(photo("gone").status, PhotoStatus::Failed.as_str());
    assert_eq!(db.read_view().pending_retry_uids(3).unwrap().len(), 1);

    db.discovery
        .add_pending(
            "u_watch",
            &["backlog"],
            &[PendingPhoto::new("other", "backlog", None, 1, 1)],
            &[PostRecord::new("backlog")],
        )
        .unwrap();
    media.fetched_urls.lock().unwrap().clear();
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/retry.jpg".to_owned(),
        Ok(Some(jpg)),
    );
    assert_eq!(drain([].into()).uploaded, 1);
    assert_eq!(photo("retry").status, PhotoStatus::Uploaded.as_str());
    assert_eq!(photo("other").attempts, 0);
    assert!(db.read_view().pending_retry_uids(3).unwrap().is_empty());
    assert!(
        media
            .fetched_urls
            .lock()
            .unwrap()
            .iter()
            .all(|u| u.contains("retry"))
    );
}
