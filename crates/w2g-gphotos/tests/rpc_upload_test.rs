//! Offline tests for two-stage uploads, album recovery, dedup fallback, and binary-split commits.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Barrier, Mutex, MutexGuard};

    use tempfile::tempdir;
    use w2g_core::logging::{LoggerInitOptions, setup_logging, shutdown_logging};
    use w2g_core::pacing::RETRY_UPLOAD;
    use w2g_core::shutdown::StopEvent;
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::client::{ALBUM_BATCH_SIZE, Client, RpcBackend, UploadItem};
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_gphotos::uploader::{
        AlbumStore, AttachAlbumRequest, BatchUploadError, BatchUploadRequest, LibraryUploadRequest,
        UploadResult, attach_uploaded_items_to_album, dedup_keys_for, retry_upload_concurrency,
        stage_batch_upload, upload_batch_to_album, upload_batch_to_album_detailed,
        upload_items_to_library,
    };

    use crate::support::{MemoryAlbumStore, MockRpcBackend, page_with_albums};

    static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct LoggingTestGuard {
        _guard: MutexGuard<'static, ()>,
    }

    impl LoggingTestGuard {
        fn acquire() -> Self {
            Self {
                _guard: w2g_core::lock_mutex(&LOG_TEST_LOCK),
            }
        }
    }

    impl Drop for LoggingTestGuard {
        fn drop(&mut self) {
            shutdown_logging();
        }
    }

    #[test]
    fn two_stage_upload_fallback_and_transient_skip() {
        let backend = MockRpcBackend::new();
        let item1 = UploadItem::new("image1.jpg", b"data1".to_vec(), Some(100), None, None);
        let item2 = UploadItem::new("image2.jpg", b"data2".to_vec(), Some(101), None, None);

        backend
            .commit_uploads_results
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 400,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }));
        backend
            .commit_upload_results
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 400,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }));
        backend
            .commit_upload_results
            .lock()
            .unwrap()
            .push(Ok("mk_2".to_owned()));

        let client = Client::with_backend("androidId=123", backend.as_backend());
        let results = client
            .upload(&[item1.clone(), item2.clone()], 2, true)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results.values().next().map(String::as_str), Some("mk_2"));
        assert!(
            results
                .keys()
                .all(|k| k == "image1.jpg" || k == "image2.jpg")
        );
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 2);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 2);

        // Exhausted transient 409 skips per-item fallback (after bounded conflict retries)
        let backend2 = MockRpcBackend::new();
        for _ in 0..3 {
            backend2
                .commit_uploads_results
                .lock()
                .unwrap()
                .push(Err(RpcError::HttpStatus {
                    status: 409,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                }));
        }
        let client2 =
            Client::with_backend("androidId=123", backend2.as_backend()).with_retry_sleeps(false);
        let staged = client2
            .stage_upload(&[item1, item2], 2, true, None)
            .unwrap();
        let res2 = client2.commit_staged(&staged, 2).unwrap();
        assert!(res2.is_empty());
        assert_eq!(backend2.commit_uploads_calls.load(Ordering::SeqCst), 3);
        assert_eq!(backend2.commit_upload_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stage_upload_honors_stop_signal_and_redacts_urls() {
        let _log_guard = LoggingTestGuard::acquire();
        let log_tmp = tempdir().unwrap();
        let log_file = setup_logging(&LoggerInitOptions {
            log_dir: Some(log_tmp.path()),
            job: Some("test"),
            enable_stderr: false,
            singleton_threads: None,
        })
        .unwrap();

        let backend = MockRpcBackend::new();
        let stop = StopEvent::new();

        let items: Vec<UploadItem> = (0..3)
            .map(|i| {
                UploadItem::new(
                    format!("img{i}.jpg"),
                    vec![i as u8 + 1; 8],
                    Some(100 + i),
                    None,
                    None,
                )
            })
            .collect();
        stop.set();
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let staged = client.stage_upload(&items, 1, true, Some(&stop)).unwrap();
        assert_eq!(staged.staged_commits, Vec::<CommitItem>::new());
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 0);

        let backend_err = MockRpcBackend::new();
        for _ in 0..3 {
            backend_err
                .upload_results
                .lock()
                .unwrap()
                .push(Err(RpcError::HttpStatus {
                    status: 409,
                    url: "https://photosdata-pa.googleapis.com/6439526531001121323/16538846908252377752?upload_id=SECRET"
                        .to_owned(),
                    body: String::new(),
                    retry_after: None,
                }));
        }
        let client_err = Client::with_backend("androidId=123", backend_err);
        let _ = client_err.stage_upload(&items, 1, true, None).unwrap();
        shutdown_logging();

        let log_contents = std::fs::read_to_string(&log_file).unwrap();
        let agg_line = log_contents
            .lines()
            .find(|line| line.contains("WARNING") && line.contains("Error uploading 3/3 item(s)"))
            .expect("aggregated warning logged");
        assert!(agg_line.contains("https://photosdata-pa.googleapis.com/<session>"));
        assert!(!agg_line.contains("6439526531001121323"));
        assert!(!agg_line.contains("SECRET"));
    }

    #[test]
    fn uploader_does_not_replace_a_rejected_saved_id_by_title() {
        let backend = MockRpcBackend::new();
        backend
            .add_media_results
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 403,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }));
        backend
            .library_pages
            .lock()
            .unwrap()
            .push(Ok(page_with_albums(&[
                ("other_id", "Another"),
                ("real_id", "Test Album"),
            ])));

        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        db.set_album_id("Test Album", "dead_id").unwrap();

        let items = vec![UploadItem::new(
            "img1.jpg",
            b"bytes".to_vec(),
            Some(123),
            Some(vec![1; 20]),
            None,
        )];
        let err = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Test Album",
                db: &db,
                threads: 1,
                max_upload_attempts: RETRY_UPLOAD.attempts,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, RpcError::AlbumBindingBlocked(_)));
        assert_eq!(
            db.get_album_id("Test Album").unwrap().as_deref(),
            Some("dead_id")
        );
        assert_eq!(
            *backend.add_media_calls.lock().unwrap(),
            vec![("dead_id".to_owned(), vec!["mk_1".to_owned()])]
        );
        assert!(backend.reorder_calls.lock().unwrap().is_empty());
        assert!(db.sorted_albums.lock().unwrap().is_empty());
    }

    #[test]
    fn ambiguous_exact_title_never_writes_to_a_destination_or_retries_from_cache() {
        let backend = MockRpcBackend::new();
        let mut first = page_with_albums(&[("first_id", "Album A")]);
        first.resume_token = "next_page".to_owned();
        backend.library_pages.lock().unwrap().extend([
            Ok(first),
            Ok(page_with_albums(&[("second_id", "Album A")])),
            // Any unintended retry that refreshes the catalog would only see one match.
            Ok(page_with_albums(&[("second_id", "Album A")])),
        ]);
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        let items = [UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            None,
            None,
            None,
        )];
        let library = UploadResult {
            media_keys: [("img.jpg".to_owned(), "media_id".to_owned())].into(),
            ..UploadResult::default()
        };
        let request = AttachAlbumRequest {
            items: &items,
            album_name: "Album A",
            db: &db,
            batch: 1,
            stop_event: None,
            started_at: std::time::Instant::now(),
        };

        for _ in 0..2 {
            let err = attach_uploaded_items_to_album(&client, request, &library).unwrap_err();
            assert!(matches!(&err, RpcError::AmbiguousAlbumTitle { title } if title == "Album A"));
            assert!(err.to_string().contains("only the intended destination"));
        }
        assert_eq!(backend.library_pages.lock().unwrap().len(), 1);
        assert!(backend.create_album_calls.lock().unwrap().is_empty());
        assert!(backend.add_media_calls.lock().unwrap().is_empty());
        assert!(backend.reorder_calls.lock().unwrap().is_empty());
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 0);
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 0);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 0);
        assert!(db.set_calls.lock().unwrap().is_empty());

        // An already saved ID is authoritative even when the title is ambiguous.
        db.set_album_id("Album A", "first_id").unwrap();
        assert_eq!(
            attach_uploaded_items_to_album(&client, request, &library)
                .unwrap()
                .count,
            1
        );
        assert_eq!(
            backend.add_media_calls.lock().unwrap().as_slice(),
            &[("first_id".to_owned(), vec!["media_id".to_owned()])]
        );
        assert!(backend.reorder_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn stale_id_never_looks_up_same_title_fallbacks() {
        let backend = MockRpcBackend::new();
        backend
            .add_media_results
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 403,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }));
        backend
            .library_pages
            .lock()
            .unwrap()
            .push(Ok(page_with_albums(&[
                ("first_id", "Album A"),
                ("second_id", "Album A"),
            ])));
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        db.set_album_id("Album A", "stale_id").unwrap();
        let items = [UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            None,
            None,
            None,
        )];
        let library = UploadResult {
            media_keys: [("img.jpg".to_owned(), "media_id".to_owned())].into(),
            ..UploadResult::default()
        };
        let err = attach_uploaded_items_to_album(
            &client,
            AttachAlbumRequest {
                items: &items,
                album_name: "Album A",
                db: &db,
                batch: 1,
                stop_event: None,
                started_at: std::time::Instant::now(),
            },
            &library,
        )
        .unwrap_err();

        assert!(matches!(err, RpcError::AlbumBindingBlocked(_)));
        assert_eq!(
            db.get_album_id("Album A").unwrap().as_deref(),
            Some("stale_id")
        );
        assert_eq!(db.set_calls.lock().unwrap().len(), 1);
        assert_eq!(backend.library_pages.lock().unwrap().len(), 1);
        assert_eq!(
            backend.add_media_calls.lock().unwrap().as_slice(),
            &[("stale_id".to_owned(), vec!["media_id".to_owned()])]
        );
        assert!(backend.create_album_calls.lock().unwrap().is_empty());
        assert!(backend.reorder_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_live_run_does_not_attach_to_an_id_that_changed_after_preflight() {
        let backend = MockRpcBackend::new();
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let _bindings = client
            .enforce_album_bindings(
                [(("Album A".to_owned(), None), "verified_id".to_owned())].into(),
            )
            .unwrap();
        let db = MemoryAlbumStore::default();
        db.set_album_id("Album A", "changed_id").unwrap();
        let items = [UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            None,
            None,
            None,
        )];
        let library = UploadResult {
            media_keys: [("img.jpg".to_owned(), "media_id".to_owned())].into(),
            ..UploadResult::default()
        };
        let err = attach_uploaded_items_to_album(
            &client,
            AttachAlbumRequest {
                items: &items,
                album_name: "Album A",
                db: &db,
                batch: 1,
                stop_event: None,
                started_at: std::time::Instant::now(),
            },
            &library,
        )
        .unwrap_err();
        assert!(matches!(err, RpcError::AlbumBindingBlocked(_)));
        assert!(backend.add_media_calls.lock().unwrap().is_empty());
        assert!(backend.create_album_calls.lock().unwrap().is_empty());
        assert_eq!(
            db.get_album_id("Album A").unwrap().as_deref(),
            Some("changed_id")
        );
    }

    #[test]
    fn lazy_destination_verification_is_cached_and_rejects_changed_ids() {
        let backend = MockRpcBackend::new();
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let _bindings = client.begin_album_bindings().unwrap();

        client
            .ensure_album_destination("Album A", None, "verified_id", None)
            .unwrap();
        client
            .ensure_album_destination("Album A", None, "verified_id", None)
            .unwrap();
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 1);

        let err = client
            .ensure_album_destination("Album A", None, "changed_id", None)
            .unwrap_err();
        assert!(matches!(err, RpcError::AlbumBindingBlocked(_)), "{err:?}");
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failed_destination_verification_is_cached_only_for_the_run() {
        let backend = MockRpcBackend::new();
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert("missing_id".to_owned());
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        {
            let _bindings = client.begin_album_bindings().unwrap();
            for _ in 0..2 {
                assert!(
                    client
                        .ensure_album_destination("Album A", None, "missing_id", None)
                        .is_err()
                );
            }
        }
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 1);
        assert!(
            client
                .ensure_album_destination("Album A", None, "missing_id", None)
                .is_err()
        );
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn changing_a_binding_during_its_first_probe_never_verifies_the_replacement() {
        let backend = MockRpcBackend::new();
        let client = Client::with_backend("mock", backend.as_backend()).with_retry_sleeps(false);
        let _guard = client.begin_album_bindings().unwrap();
        let (entered, release) = backend.pause_next_collection();
        std::thread::scope(|scope| {
            let original =
                scope.spawn(|| client.ensure_album_destination("A", None, "original", None));
            entered
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let changed = client.ensure_album_destination("A", None, "replacement", None);
            release.send(()).unwrap();
            original.join().unwrap().unwrap();
            assert!(
                matches!(changed, Err(RpcError::AlbumBindingBlocked(_))),
                "{changed:?}"
            );
        });
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn late_verification_cannot_publish_into_the_next_run() {
        let backend = MockRpcBackend::new();
        let client = Client::with_backend("mock", backend.as_backend()).with_retry_sleeps(false);
        let old_guard = client.begin_album_bindings().unwrap();
        let (entered, release) = backend.pause_next_collection();
        std::thread::scope(|scope| {
            let old = scope.spawn(|| client.ensure_album_destination("A", None, "original", None));
            entered
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            drop(old_guard);
            let _new_guard = client.begin_album_bindings().unwrap();
            client
                .ensure_album_destination("A", None, "replacement", None)
                .unwrap();
            release.send(()).unwrap();
            let stale = old.join().unwrap();
            assert!(matches!(stale, Err(RpcError::Aborted(_))), "{stale:?}");
            client
                .ensure_album_destination("A", None, "replacement", None)
                .unwrap();
            assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 2);
        });
    }

    #[test]
    fn concurrent_destination_verification_runs_once() {
        let backend = MockRpcBackend::new();
        backend.collection_delay_ms.store(200, Ordering::SeqCst);
        let client = Arc::new(
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false),
        );
        let _bindings = client.begin_album_bindings().unwrap();
        let barrier = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let client = Arc::clone(&client);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    client.ensure_album_destination("Album A", None, "shared_id", None)
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap().unwrap();
        }
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn concurrent_destination_verification_failure_runs_once() {
        let backend = MockRpcBackend::new();
        backend.collection_delay_ms.store(200, Ordering::SeqCst);
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert("missing_id".to_owned());
        let client = Arc::new(
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false),
        );
        let _bindings = client.begin_album_bindings().unwrap();
        let barrier = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let client = Arc::clone(&client);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    client.ensure_album_destination("Album A", None, "missing_id", None)
                })
            })
            .collect();
        for handle in handles {
            assert!(handle.join().unwrap().is_err());
        }
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn waiting_destination_verification_returns_when_stopped() {
        let backend = MockRpcBackend::new();
        backend.collection_delay_ms.store(1000, Ordering::SeqCst);
        let client = Arc::new(
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false),
        );
        let _bindings = client.begin_album_bindings().unwrap();

        let leader = {
            let client = Arc::clone(&client);
            std::thread::spawn(move || {
                client.ensure_album_destination("Album A", None, "shared_id", None)
            })
        };
        while backend.collection_calls.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }

        let stop = StopEvent::new();
        let waiter_stop = stop.clone();
        let waiter_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waiter = {
            let client = Arc::clone(&client);
            let waiter_started = Arc::clone(&waiter_started);
            std::thread::spawn(move || {
                waiter_started.store(true, Ordering::SeqCst);
                let started = std::time::Instant::now();
                let result = client.ensure_album_destination(
                    "Album A",
                    None,
                    "shared_id",
                    Some(&waiter_stop),
                );
                (result, started.elapsed())
            })
        };
        while !waiter_started.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        stop.set();

        let (result, elapsed) = waiter.join().unwrap();
        assert!(matches!(result, Err(RpcError::Aborted(_))), "{result:?}");
        assert!(
            elapsed < std::time::Duration::from_millis(800),
            "waiter took {elapsed:?}"
        );
        leader.join().unwrap().unwrap();
        assert_eq!(backend.collection_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn create_album_sets_sort_order_once() {
        let items = vec![UploadItem::new(
            "img1.jpg",
            b"bytes".to_vec(),
            Some(123),
            Some(vec![1; 20]),
            None,
        )];
        let backend2 = MockRpcBackend::new();
        backend2
            .library_pages
            .lock()
            .unwrap()
            .push(Ok(page_with_albums(&[])));
        backend2
            .create_album_results
            .lock()
            .unwrap()
            .push(Ok("created_a".to_owned()));
        let client2 =
            Client::with_backend("androidId=123", backend2.as_backend()).with_retry_sleeps(false);
        let db2 = MemoryAlbumStore::default();
        upload_batch_to_album(
            &client2,
            BatchUploadRequest {
                items: &items,
                album_name: "Album A",
                db: &db2,
                threads: 1,
                max_upload_attempts: 2,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();
        assert_eq!(
            db2.get_album_id("Album A").unwrap().as_deref(),
            Some("created_a")
        );
        assert_eq!(
            *backend2.reorder_calls.lock().unwrap(),
            vec![("created_a".to_owned(), true)]
        );
        assert_eq!(
            *db2.sorted_albums.lock().unwrap(),
            vec!["Album A".to_owned()]
        );

        let staged = stage_batch_upload(&client2, &items, 1, true, None).unwrap();
        let res_staged = upload_batch_to_album(
            &client2,
            BatchUploadRequest {
                items: &items,
                album_name: "Album A",
                db: &db2,
                threads: 1,
                max_upload_attempts: 2,
                batch: 2,
                force_upload: true,
                stop_event: None,
                staged: Some(&staged),
            },
        )
        .unwrap();
        assert_eq!(res_staged.count, 1);
        assert_eq!(backend2.reorder_calls.lock().unwrap().len(), 1);
        assert_eq!(ALBUM_BATCH_SIZE, 500);
    }

    #[test]
    fn sort_order_failure_on_create_leaves_album_unsorted_without_failing_upload() {
        let items = vec![UploadItem::new(
            "img1.jpg",
            b"bytes".to_vec(),
            Some(123),
            Some(vec![1; 20]),
            None,
        )];
        let backend = MockRpcBackend::new();
        backend
            .library_pages
            .lock()
            .unwrap()
            .push(Ok(page_with_albums(&[])));
        backend
            .create_album_results
            .lock()
            .unwrap()
            .push(Ok("created_err".to_owned()));
        backend
            .reorder_results
            .lock()
            .unwrap()
            .push(Err(RpcError::GoogleAuthExpired {
                message: "expired".to_owned(),
                status_code: Some(401),
            }));
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        let res = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album Err",
                db: &db,
                threads: 1,
                max_upload_attempts: 2,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();
        assert_eq!(res.count, 1);
        assert_eq!(
            db.get_album_id("Album Err").unwrap().as_deref(),
            Some("created_err")
        );
        assert!(db.sorted_albums.lock().unwrap().is_empty());
    }

    #[test]
    fn empty_hash_values_and_empty_remote_keys_fall_back_cleanly() {
        let payload: Arc<[u8]> = Arc::from(b"raw-image-payload".as_slice());
        let (expected_digest, _) = calculate_sha1_hash(&payload);
        let expected_dk = sha1_bytes_to_dedup_key(&expected_digest);

        let items = vec![
            UploadItem::new(
                "empty_bytes.jpg",
                Arc::clone(&payload),
                Some(100),
                Some(Vec::new()),
                None,
            ),
            UploadItem::new("no_hash.jpg", payload, Some(101), None, None),
        ];
        let ok_names: HashSet<String> = ["empty_bytes.jpg".to_owned(), "no_hash.jpg".to_owned()]
            .into_iter()
            .collect();
        let dks = dedup_keys_for(&items, &ok_names).unwrap();
        assert_eq!(dks.get("empty_bytes.jpg"), Some(&expected_dk));
        assert_eq!(dks.get("no_hash.jpg"), Some(&expected_dk));

        // Empty remote media key returned by backend must not skip Scotty upload
        let backend = MockRpcBackend::new();
        backend
            .find_hash_results
            .lock()
            .unwrap()
            .push(Ok(Some(String::new())));
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let staged = client.stage_upload(&items[..1], 1, false, None).unwrap();
        assert!(staged.uploaded_items.is_empty());
        assert_eq!(staged.staged_commits.len(), 1);
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 1);
    }

    struct BinarySplitMockBackend {
        poisoned_files: HashSet<String>,
        transient_prefix: Option<String>,
        auth_fail_file: Option<String>,
        panic_on_file: Option<String>,
        batch_sizes: Mutex<Vec<usize>>,
        single_commits: Mutex<Vec<String>>,
    }

    impl BinarySplitMockBackend {
        fn new(
            poisoned_files: &[&str],
            transient_prefix: Option<&str>,
            auth_fail_file: Option<&str>,
        ) -> Arc<Self> {
            Self::with_panic(poisoned_files, transient_prefix, auth_fail_file, None)
        }

        fn with_panic(
            poisoned_files: &[&str],
            transient_prefix: Option<&str>,
            auth_fail_file: Option<&str>,
            panic_on_file: Option<&str>,
        ) -> Arc<Self> {
            Arc::new(Self {
                poisoned_files: poisoned_files.iter().map(|s| (*s).to_owned()).collect(),
                transient_prefix: transient_prefix.map(str::to_owned),
                auth_fail_file: auth_fail_file.map(str::to_owned),
                panic_on_file: panic_on_file.map(str::to_owned),
                batch_sizes: Mutex::new(Vec::new()),
                single_commits: Mutex::new(Vec::new()),
            })
        }

        fn as_backend(self: &Arc<Self>) -> Arc<dyn RpcBackend> {
            Arc::<Self>::clone(self)
        }

        fn assert_no_simulated_panic(&self, file_name: &str) {
            assert!(
                self.panic_on_file.as_deref() != Some(file_name),
                "simulated worker panic on {file_name}"
            );
        }
    }

    impl RpcBackend for BinarySplitMockBackend {
        fn find_remote_media_by_hash(&self, _sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            Ok(None)
        }

        fn upload_file(
            &self,
            _data: &[u8],
            _sha_hash_b64: &str,
            _file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            Ok(ScottyTicket {
                status: 1,
                session_token: b"tok".to_vec(),
                ..ScottyTicket::default()
            })
        }

        fn commit_upload(
            &self,
            item: &CommitItem,
            _quality: UploadQuality,
        ) -> Result<String, RpcError> {
            self.assert_no_simulated_panic(&item.file_name);
            self.single_commits
                .lock()
                .unwrap()
                .push(item.file_name.clone());
            if self.auth_fail_file.as_deref() == Some(item.file_name.as_str()) {
                return Err(RpcError::GoogleAuthExpired {
                    message: "expired".to_owned(),
                    status_code: Some(401),
                });
            }
            if self.poisoned_files.contains(&item.file_name) {
                return Err(RpcError::HttpStatus {
                    status: 400,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                });
            }
            Ok(format!("mk-{}", item.file_name))
        }

        fn commit_uploads(
            &self,
            items: &[CommitItem],
            _quality: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            if items.len() <= 4 {
                for item in items {
                    self.assert_no_simulated_panic(&item.file_name);
                }
            }
            self.batch_sizes.lock().unwrap().push(items.len());
            if let Some(auth_file) = &self.auth_fail_file
                && items.len() <= 2
                && items.iter().any(|i| &i.file_name == auth_file)
            {
                return Err(RpcError::GoogleAuthExpired {
                    message: "expired".to_owned(),
                    status_code: Some(401),
                });
            }
            if let Some(prefix) = &self.transient_prefix
                && items.len() <= 4
                && items.iter().all(|i| i.file_name.starts_with(prefix))
            {
                return Err(RpcError::HttpStatus {
                    status: 429,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                });
            }
            if items
                .iter()
                .any(|i| self.poisoned_files.contains(&i.file_name))
            {
                return Err(RpcError::HttpStatus {
                    status: 400,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                });
            }
            Ok(items
                .iter()
                .map(|i| Some(format!("mk-{}", i.file_name)))
                .collect())
        }

        fn create_album(
            &self,
            _album_name: &str,
            _media_keys: &[String],
        ) -> Result<String, RpcError> {
            Ok("album".to_owned())
        }

        fn add_media_to_album(
            &self,
            _album_id: &str,
            _media_keys: &[String],
        ) -> Result<(), RpcError> {
            Ok(())
        }

        fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }

        fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }

        fn set_item_caption(&self, _dedup_key: &str, _caption: &str) -> Result<(), RpcError> {
            Ok(())
        }

        fn set_favorite(&self, _dedup_key: &str, _favorite: bool) -> Result<(), RpcError> {
            Ok(())
        }

        fn set_favorites(&self, _dedup_keys: &[String], _favorite: bool) -> Result<(), RpcError> {
            Ok(())
        }

        fn move_remote_media_to_trash(&self, _dedup_keys: &[String]) -> Result<(), RpcError> {
            Ok(())
        }
    }

    #[test]
    fn binary_split_fallback_isolates_bad_items_and_stops_on_transient_or_auth() {
        let items: Vec<UploadItem> = (0_u8..8)
            .map(|i| {
                UploadItem::new(
                    format!("img{i}.jpg"),
                    vec![i + 1; 8],
                    Some(100 + i64::from(i)),
                    None,
                    None,
                )
            })
            .collect();

        // 1. Single poisoned item ("img5.jpg") in 8-item chunk:
        //    - [0..4] commits via commit_uploads(4)
        //    - [6..8] commits via commit_uploads(2)
        //    - only [4] and [5] hit commit_upload (2 leaves vs 8!)
        let backend = BinarySplitMockBackend::new(&["img5.jpg"], None, None);
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let results = client.upload(&items, 4, true).unwrap();
        assert_eq!(results.len(), 7);
        assert!(!results.contains_key("img5.jpg"));
        for i in [0, 1, 2, 3, 4, 6, 7] {
            assert_eq!(
                results.get(&format!("img{i}.jpg")).map(String::as_str),
                Some(format!("mk-img{i}.jpg").as_str())
            );
        }
        let single_calls = backend.single_commits.lock().unwrap().clone();
        assert_eq!(single_calls.len(), 2);
        assert!(single_calls.contains(&"img4.jpg".to_owned()));
        assert!(single_calls.contains(&"img5.jpg".to_owned()));
        let batch_sizes = backend.batch_sizes.lock().unwrap().clone();
        assert!(batch_sizes.contains(&4));
        assert!(batch_sizes.contains(&2));

        // 2. Explicit throttling (429) on a subchunk halts further splitting for that subchunk.
        let transient_items: Vec<UploadItem> = (0_u8..8)
            .map(|i| {
                let name = if i < 4 {
                    format!("tr_{i}.jpg")
                } else {
                    format!("ok_{i}.jpg")
                };
                UploadItem::new(name, vec![i + 1; 8], Some(200 + i64::from(i)), None, None)
            })
            .collect();
        let transient_backend = BinarySplitMockBackend::new(&["tr_0.jpg"], Some("tr_"), None);
        let transient_client =
            Client::with_backend("androidId=123", transient_backend.as_backend());
        let transient_res = transient_client.upload(&transient_items, 2, true).unwrap();
        assert_eq!(transient_res.len(), 4);
        assert!(transient_backend.single_commits.lock().unwrap().is_empty());

        // 3. Auth failure during binary split aborts and propagates GoogleAuthExpired.
        let auth_backend = BinarySplitMockBackend::new(&["img6.jpg"], None, Some("img6.jpg"));
        let auth_client = Client::with_backend("androidId=123", auth_backend.as_backend());
        let auth_err = auth_client.upload(&items, 4, true).unwrap_err();
        assert!(matches!(auth_err, RpcError::GoogleAuthExpired { .. }));

        // 4. 1-item failing chunk in commit_staged skips redundant commit_upload replay.
        let single_backend = BinarySplitMockBackend::new(&["img5.jpg"], None, None);
        let single_client = Client::with_backend("androidId=123", single_backend.as_backend());
        let single_res = single_client.upload(&items[5..6], 4, true).unwrap();
        assert!(single_res.is_empty());
        assert_eq!(*single_backend.batch_sizes.lock().unwrap(), vec![1]);
        assert!(single_backend.single_commits.lock().unwrap().is_empty());

        // 5. Worker panic during commit_chunk_fallback unwinds cleanly without deadlocking peer workers.
        let panic_backend =
            BinarySplitMockBackend::with_panic(&["img0.jpg"], None, None, Some("img0.jpg"));
        let panic_client = Client::with_backend("androidId=123", panic_backend.as_backend());
        let staged = panic_client
            .stage_upload(&items[..4], 4, true, None)
            .unwrap();
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            panic_client.commit_chunk_fallback(&staged.staged_commits, 4)
        }));
        assert!(panic_res.is_err());
    }

    #[test]
    fn uploader_routes_mixed_years_to_the_saved_shard_and_primary() {
        use w2g_core::datetime::display_year_start_unix_secs;
        use w2g_gphotos::uploader::StoredShardTarget;

        let backend = MockRpcBackend::new();
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let store = MemoryAlbumStore::default();
        store
            .albums
            .lock()
            .unwrap()
            .insert("Artist".to_owned(), "primary_id".to_owned());
        store.shards.lock().unwrap().insert(
            "Artist".to_owned(),
            vec![StoredShardTarget {
                start_year: 2015,
                end_year: 2022,
                album_id: "tracked_shard_id".to_owned(),
            }],
        );

        let ts_2013 = display_year_start_unix_secs(2013).unwrap() + 1000;
        let ts_2019 = display_year_start_unix_secs(2019).unwrap() + 1000;
        let ts_2025 = display_year_start_unix_secs(2025).unwrap() + 1000;
        backend.commit_uploads_results.lock().unwrap().push(Ok(vec![
            Some("mk_1".into()),
            Some("mk_2".into()),
            Some("mk_3".into()),
            Some("mk_2".into()),
        ]));
        let items = vec![
            UploadItem::new("old_2019.jpg", b"old".to_vec(), Some(ts_2019), None, None),
            UploadItem::new("new_2025.jpg", b"new".to_vec(), Some(ts_2025), None, None),
            // Older than the first shard's start year: must not be misrouted into it.
            UploadItem::new(
                "older_2013.jpg",
                b"older".to_vec(),
                Some(ts_2013),
                None,
                None,
            ),
            UploadItem::new("repost.jpg", b"new".to_vec(), Some(ts_2019), None, None),
        ];

        let res = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Artist",
                db: &store,
                threads: 1,
                max_upload_attempts: 1,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();
        assert_eq!(res.count, 4);

        let add_calls = backend.add_media_calls.lock().unwrap().clone();
        assert_eq!(
            add_calls,
            vec![
                ("tracked_shard_id".to_owned(), vec!["mk_1".to_owned()]),
                (
                    "primary_id".to_owned(),
                    vec!["mk_2".to_owned(), "mk_3".to_owned()],
                ),
            ]
        );
        let updated_shards = store.get_album_shards("Artist").unwrap();
        assert_eq!(updated_shards[0].album_id, "tracked_shard_id");
        assert!(backend.reorder_calls.lock().unwrap().is_empty());
        assert!(store.sorted_shards.lock().unwrap().is_empty());
    }

    #[test]
    fn split_library_upload_and_per_album_attach_shares_commit_rpc_across_albums() {
        let backend = MockRpcBackend::new();
        backend.commit_uploads_results.lock().unwrap().push(Ok(vec![
            Some("mk_a1".to_owned()),
            Some("mk_a2".to_owned()),
            Some("mk_b1".to_owned()),
        ]));
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let store = MemoryAlbumStore::default();
        store
            .albums
            .lock()
            .unwrap()
            .insert("AlbA".to_owned(), "id_a".to_owned());
        store
            .albums
            .lock()
            .unwrap()
            .insert("AlbB".to_owned(), "id_b".to_owned());

        let items_a = vec![
            UploadItem::new("a1.jpg", b"a1".to_vec(), Some(100), None, None),
            UploadItem::new("a2.jpg", b"a2".to_vec(), Some(101), None, None),
        ];
        let items_b = vec![UploadItem::new(
            "b1.jpg",
            b"b1".to_vec(),
            Some(102),
            None,
            None,
        )];
        let all_items: Vec<UploadItem> = items_a.iter().chain(items_b.iter()).cloned().collect();

        let started_at = std::time::Instant::now();
        let lib_res = upload_items_to_library(
            &client,
            LibraryUploadRequest {
                items: &all_items,
                threads: 2,
                max_upload_attempts: 1,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();
        assert_eq!(lib_res.count, 3);
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);

        let res_a = attach_uploaded_items_to_album(
            &client,
            AttachAlbumRequest {
                items: &items_a,
                album_name: "AlbA",
                db: &store,
                batch: 1,
                stop_event: None,
                started_at,
            },
            &lib_res,
        )
        .unwrap();
        assert_eq!(res_a.count, 2);
        assert!(res_a.media_keys.contains_key("a1.jpg"));
        assert!(!res_a.media_keys.contains_key("b1.jpg"));

        let res_b = attach_uploaded_items_to_album(
            &client,
            AttachAlbumRequest {
                items: &items_b,
                album_name: "AlbB",
                db: &store,
                batch: 1,
                stop_event: None,
                started_at,
            },
            &lib_res,
        )
        .unwrap();
        assert_eq!(res_b.count, 1);
        assert!(res_b.media_keys.contains_key("b1.jpg"));

        let add_calls = backend.add_media_calls.lock().unwrap().clone();
        assert_eq!(
            add_calls,
            vec![
                (
                    "id_a".to_owned(),
                    vec!["mk_a1".to_owned(), "mk_a2".to_owned()]
                ),
                ("id_b".to_owned(), vec!["mk_b1".to_owned()]),
            ]
        );
    }

    #[test]
    fn retry_upload_concurrency_halves_and_clamps() {
        assert_eq!(retry_upload_concurrency(1), 1);
        assert_eq!(retry_upload_concurrency(2), 1);
        assert_eq!(retry_upload_concurrency(4), 2);
        assert_eq!(retry_upload_concurrency(8), 4);
        assert_eq!(retry_upload_concurrency(12), 4);
    }

    #[test]
    fn upload_items_to_library_and_attach_preserve_and_clear_item_errors() {
        let backend = MockRpcBackend::new();
        // Attempt 1 (threads=1): a.jpg succeeds, b.jpg times out, c.jpg resets.
        // Attempt 2 (retry): b.jpg succeeds (error must clear), c.jpg times out again.
        *backend.upload_results.lock().unwrap() = vec![
            Ok(ScottyTicket {
                status: 1,
                ..ScottyTicket::default()
            }),
            Err(RpcError::Transport {
                message: "request timed out after 120s".to_owned(),
                is_timeout: true,
                url: Some(
                    "https://photos.googleapis.com/data/upload/uploadmedia/interactive".to_owned(),
                ),
            }),
            Err(RpcError::Transport {
                message: "connection reset".to_owned(),
                is_timeout: false,
                url: Some(
                    "https://photos.googleapis.com/data/upload/uploadmedia/interactive".to_owned(),
                ),
            }),
            Ok(ScottyTicket {
                status: 1,
                ..ScottyTicket::default()
            }),
            Err(RpcError::Transport {
                message: "request timed out after 150s".to_owned(),
                is_timeout: true,
                url: Some(
                    "https://photos.googleapis.com/data/upload/uploadmedia/interactive".to_owned(),
                ),
            }),
        ];
        *backend.commit_uploads_results.lock().unwrap() = vec![
            Ok(vec![Some("mk_a".to_owned())]),
            Ok(vec![Some("mk_b".to_owned())]),
        ];

        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let items_ab = [
            UploadItem::new("a.jpg", b"a".to_vec(), Some(100), None, None),
            UploadItem::new("b.jpg", b"b".to_vec(), Some(101), None, None),
        ];
        let items_c = [UploadItem::new(
            "c.jpg",
            b"c".to_vec(),
            Some(102),
            None,
            None,
        )];
        let all_items: Vec<UploadItem> = items_ab.iter().chain(items_c.iter()).cloned().collect();

        let lib_res = upload_items_to_library(
            &client,
            LibraryUploadRequest {
                items: &all_items,
                threads: 1,
                max_upload_attempts: 2,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();

        assert_eq!(lib_res.count, 2);
        assert_eq!(
            lib_res.media_keys.get("a.jpg").map(String::as_str),
            Some("mk_a")
        );
        assert_eq!(
            lib_res.media_keys.get("b.jpg").map(String::as_str),
            Some("mk_b")
        );
        assert!(!lib_res.media_keys.contains_key("c.jpg"));
        assert!(!lib_res.item_errors.contains_key("b.jpg"));
        assert_eq!(lib_res.item_errors.len(), 1);
        assert!(
            lib_res
                .item_errors
                .get("c.jpg")
                .is_some_and(|e| e.contains("request timed out after 150s"))
        );

        let store = MemoryAlbumStore::default();
        store
            .albums
            .lock()
            .unwrap()
            .insert("AlbC".to_owned(), "id_c".to_owned());
        let res_c = attach_uploaded_items_to_album(
            &client,
            AttachAlbumRequest {
                items: &items_c,
                album_name: "AlbC",
                db: &store,
                batch: 1,
                stop_event: None,
                started_at: std::time::Instant::now(),
            },
            &lib_res,
        )
        .unwrap();
        assert_eq!(res_c.count, 0);
        assert!(
            res_c
                .item_errors
                .get("c.jpg")
                .is_some_and(|e| e.contains("request timed out after 150s"))
        );
    }

    #[test]
    fn stage2_rejection_populates_upload_result_item_errors() {
        let backend2 = MockRpcBackend::new();
        *backend2.commit_uploads_results.lock().unwrap() =
            vec![Ok(vec![Some("mk_x1".to_owned()), None])];
        let client2 =
            Client::with_backend("androidId=123", backend2.as_backend()).with_retry_sleeps(false);
        let stage2_items = [
            UploadItem::new("x1.jpg", b"x1".to_vec(), Some(100), None, None),
            UploadItem::new("x2.jpg", b"x2".to_vec(), Some(101), None, None),
        ];
        let lib2 = upload_items_to_library(
            &client2,
            LibraryUploadRequest {
                items: &stage2_items,
                threads: 1,
                max_upload_attempts: 1,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();
        assert_eq!(lib2.count, 1);
        assert_eq!(
            lib2.item_errors.get("x2.jpg").map(String::as_str),
            Some("File upload rejected by api")
        );
    }

    #[derive(Default)]
    struct PreemptGateState {
        bg_started: usize,
        fg_entered: bool,
        release_first_two: bool,
        order: Vec<String>,
    }

    struct PreemptBackend {
        state: Mutex<PreemptGateState>,
        cv: std::sync::Condvar,
    }

    impl RpcBackend for PreemptBackend {
        fn find_remote_media_by_hash(&self, _sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            let mut guard = self.state.lock().unwrap();
            guard.fg_entered = true;
            self.cv.notify_all();
            drop(guard);
            Ok(None)
        }

        fn upload_file(
            &self,
            data: &[u8],
            _sha_hash_b64: &str,
            _file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            if data == b"bg_bytes" {
                let mut guard = self.state.lock().unwrap();
                guard.bg_started += 1;
                let idx = guard.bg_started;
                guard.order.push(format!("bg_{idx}"));
                self.cv.notify_all();
                if idx <= 2 {
                    let (g, _) = self
                        .cv
                        .wait_timeout_while(guard, std::time::Duration::from_secs(3), |s| {
                            !s.release_first_two
                        })
                        .unwrap();
                    drop(g);
                }
            } else {
                let mut guard = self.state.lock().unwrap();
                guard.order.push("fg".to_owned());
                self.cv.notify_all();
            }
            Ok(ScottyTicket {
                status: 1,
                ..ScottyTicket::default()
            })
        }

        fn commit_upload(
            &self,
            item: &CommitItem,
            _quality: UploadQuality,
        ) -> Result<String, RpcError> {
            Ok(format!("mk_{}", item.file_name))
        }

        fn commit_uploads(
            &self,
            items: &[CommitItem],
            _quality: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            Ok(items
                .iter()
                .map(|i| Some(format!("mk_{}", i.file_name)))
                .collect())
        }

        fn create_album(
            &self,
            _album_name: &str,
            _media_keys: &[String],
        ) -> Result<String, RpcError> {
            Ok("alb_fg".to_owned())
        }

        fn add_media_to_album(
            &self,
            _album_media_key: &str,
            _media_keys: &[String],
        ) -> Result<(), RpcError> {
            Ok(())
        }

        fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }

        fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }

        fn set_item_caption(&self, _dedup_key: &str, _caption: &str) -> Result<(), RpcError> {
            Ok(())
        }

        fn set_favorite(&self, _dedup_key: &str, _is_favorite: bool) -> Result<(), RpcError> {
            Ok(())
        }

        fn set_favorites(
            &self,
            _dedup_keys: &[String],
            _is_favorite: bool,
        ) -> Result<(), RpcError> {
            Ok(())
        }

        fn move_remote_media_to_trash(&self, _dedup_keys: &[String]) -> Result<(), RpcError> {
            Ok(())
        }
    }

    #[test]
    fn foreground_upload_preempts_background_stage_upload() {
        use std::sync::Condvar;
        use std::time::Duration;

        let backend = Arc::new(PreemptBackend {
            state: Mutex::new(PreemptGateState::default()),
            cv: Condvar::new(),
        });
        let client = Arc::new(
            Client::with_backend("androidId=123", Arc::<PreemptBackend>::clone(&backend))
                .with_retry_sleeps(false),
        );

        let bg_items: Vec<UploadItem> = (1..=4)
            .map(|i| {
                UploadItem::new(
                    format!("bg_{i}.jpg"),
                    b"bg_bytes".to_vec(),
                    Some(100 + i),
                    None,
                    None,
                )
            })
            .collect();
        let fg_items = [UploadItem::new(
            "fg.jpg",
            b"fg_bytes".to_vec(),
            Some(200),
            None,
            None,
        )];

        let bg_client = Arc::clone(&client);
        let bg_handle =
            std::thread::spawn(move || bg_client.stage_upload(&bg_items, 2, true, None));

        let bg_guard = backend
            .cv
            .wait_timeout_while(backend.state.lock().unwrap(), Duration::from_secs(3), |s| {
                s.bg_started < 2
            })
            .unwrap()
            .0;
        assert_eq!(bg_guard.bg_started, 2);
        drop(bg_guard);

        let fg_client = Arc::clone(&client);
        let fg_handle = std::thread::spawn(move || {
            let store = MemoryAlbumStore::default();
            upload_batch_to_album(
                &fg_client,
                BatchUploadRequest {
                    items: &fg_items,
                    album_name: "FgAlb",
                    db: &store,
                    threads: 2,
                    max_upload_attempts: 1,
                    batch: 1,
                    force_upload: false,
                    stop_event: None,
                    staged: None,
                },
            )
        });

        let fg_guard = backend
            .cv
            .wait_timeout_while(backend.state.lock().unwrap(), Duration::from_secs(3), |s| {
                !s.fg_entered
            })
            .unwrap()
            .0;
        assert!(fg_guard.fg_entered);
        drop(fg_guard);

        let mut rel_guard = backend.state.lock().unwrap();
        rel_guard.release_first_two = true;
        backend.cv.notify_all();
        drop(rel_guard);

        let staged_bg = bg_handle.join().unwrap().unwrap();
        let fg_res = fg_handle.join().unwrap().unwrap();
        assert_eq!(staged_bg.staged_commits.len(), 4);
        assert_eq!(fg_res.count, 1);

        let order = backend.state.lock().unwrap().order.clone();
        let fg_pos = order.iter().position(|x| x == "fg").unwrap();
        let bg3_pos = order.iter().position(|x| x == "bg_3").unwrap();
        assert!(
            fg_pos < bg3_pos,
            "expected foreground upload to preempt bg_3, got order: {order:?}"
        );
    }

    #[test]
    fn detailed_upload_preserves_committed_result_when_album_attach_fails() {
        let backend = MockRpcBackend::new();
        for _ in 0..3 {
            backend
                .add_media_results
                .lock()
                .unwrap()
                .push(Err(RpcError::Other("album unavailable".to_owned())));
        }
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        db.set_album_id("Test Album", "stored_id").unwrap();
        let items = vec![UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            Some(123),
            Some(vec![1; 20]),
            None,
        )];

        let err = upload_batch_to_album_detailed(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Test Album",
                db: &db,
                threads: 1,
                max_upload_attempts: 1,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap_err();

        let BatchUploadError::AttachFailed { committed, source } = err else {
            panic!("expected AttachFailed, got {err:?}");
        };
        assert!(source.to_string().contains("album unavailable"));
        assert_eq!(committed.count, 1);
        assert_eq!(
            committed.media_keys.get("img.jpg").map(String::as_str),
            Some("mk_1")
        );
        assert!(committed.dedup_keys.contains_key("img.jpg"));
    }

    #[test]
    fn transient_album_listing_failure_does_not_create_a_duplicate_album() {
        let backend = MockRpcBackend::new();
        backend
            .library_pages
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 500,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }));
        backend
            .library_pages
            .lock()
            .unwrap()
            .push(Ok(page_with_albums(&[
                ("existing_id", "Album A"),
                ("existing_id", "Album A"),
                ("another_id", "album a"),
            ])));
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        let items = vec![UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            Some(123),
            None,
            None,
        )];

        let res = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album A",
                db: &db,
                threads: 1,
                max_upload_attempts: 1,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();

        assert_eq!(res.count, 1);
        assert_eq!(
            db.get_album_id("Album A").unwrap().as_deref(),
            Some("existing_id")
        );
        assert!(backend.create_album_calls.lock().unwrap().is_empty());
        assert!(backend.reorder_calls.lock().unwrap().is_empty());
        assert!(db.sorted_albums.lock().unwrap().is_empty());
    }

    #[test]
    fn transient_attach_failure_retries_only_the_saved_id() {
        let backend = MockRpcBackend::new();
        for _ in 0..2 {
            backend
                .add_media_results
                .lock()
                .unwrap()
                .push(Err(RpcError::HttpStatus {
                    status: 503,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                }));
        }
        backend.add_media_results.lock().unwrap().push(Ok(()));
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        db.set_album_id("Album A", "saved_id").unwrap();
        let items = vec![UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            Some(123),
            None,
            None,
        )];

        upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album A",
                db: &db,
                threads: 1,
                max_upload_attempts: 1,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();

        assert_eq!(
            db.get_album_id("Album A").unwrap().as_deref(),
            Some("saved_id")
        );
        let calls = backend.add_media_calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec![
                ("saved_id".to_owned(), vec!["mk_1".to_owned()]),
                ("saved_id".to_owned(), vec!["mk_1".to_owned()]),
                ("saved_id".to_owned(), vec!["mk_1".to_owned()]),
            ]
        );
    }

    #[test]
    fn batch_commit_count_mismatch_is_not_recommitted_via_binary_split() {
        let backend = MockRpcBackend::new();
        backend.commit_uploads_results.lock().unwrap().push(Err(
            RpcError::BatchCommitCountMismatch {
                expected: 2,
                actual: 1,
            },
        ));
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let items = vec![
            UploadItem::new("a.jpg", b"a".to_vec(), Some(1), None, None),
            UploadItem::new("b.jpg", b"b".to_vec(), Some(2), None, None),
        ];
        let staged = client.stage_upload(&items, 1, true, None).unwrap();

        let outcome = client.commit_staged_detailed(&staged, 2).unwrap();
        assert!(outcome.media_keys.is_empty());
        assert_eq!(outcome.item_errors.len(), 2);
        assert!(
            outcome
                .item_errors
                .values()
                .all(|e| e.contains("Batch commit returned"))
        );
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn wire_decode_failure_resolves_by_hash_without_recommitting() {
        let backend = MockRpcBackend::new();
        backend
            .commit_uploads_results
            .lock()
            .unwrap()
            .push(Err(RpcError::WireDecode("garbage 200 body".to_owned())));
        backend
            .find_hash_results
            .lock()
            .unwrap()
            .extend([Ok(Some("mk-a".to_owned())), Ok(Some("mk-b".to_owned()))]);
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let items = vec![
            UploadItem::new("a.jpg", b"a".to_vec(), Some(1), None, None),
            UploadItem::new("b.jpg", b"b".to_vec(), Some(2), None, None),
        ];
        let staged = client.stage_upload(&items, 1, true, None).unwrap();

        let outcome = client.commit_staged_detailed(&staged, 2).unwrap();
        let mut keys: Vec<&str> = outcome.media_keys.values().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["mk-a", "mk-b"]);
        assert!(outcome.item_errors.is_empty());
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 0);
    }

    fn transport_timeout() -> RpcError {
        RpcError::Transport {
            message: "request timed out".to_owned(),
            is_timeout: true,
            url: None,
        }
    }

    fn ambiguous_commit_errors() -> impl Iterator<Item = RpcError> {
        [
            transport_timeout(),
            RpcError::WireDecode("garbage 200 body".to_owned()),
            RpcError::BatchCommitCountMismatch {
                expected: 1,
                actual: 0,
            },
        ]
        .into_iter()
        .chain([500, 502, 503, 504].map(|status| RpcError::HttpStatus {
            status,
            url: String::new(),
            body: String::new(),
            retry_after: None,
        }))
    }

    fn commit_items(names: &[&str]) -> Vec<CommitItem> {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| CommitItem {
                ticket: ScottyTicket {
                    status: 1,
                    ..ScottyTicket::default()
                },
                file_name: (*name).to_owned(),
                sha1_hash: vec![i as u8 + 1; 20],
                upload_timestamp: Some(i as i64 + 1),
                caption: None,
            })
            .collect()
    }

    #[test]
    fn stage2_transport_full_chunk_recovers_by_hash_without_recommitting() {
        let backend = MockRpcBackend::new();
        backend
            .commit_uploads_results
            .lock()
            .unwrap()
            .push(Err(transport_timeout()));
        backend
            .find_hash_results
            .lock()
            .unwrap()
            .extend([Ok(Some("mk-a".to_owned())), Ok(Some("mk-b".to_owned()))]);
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let items = vec![
            UploadItem::new("a.jpg", b"a".to_vec(), Some(1), None, None),
            UploadItem::new("b.jpg", b"b".to_vec(), Some(2), None, None),
        ];
        let staged = client.stage_upload(&items, 1, true, None).unwrap();

        let outcome = client.commit_staged_detailed(&staged, 1).unwrap();

        assert_eq!(
            outcome.media_keys.get("a.jpg").map(String::as_str),
            Some("mk-a")
        );
        assert_eq!(
            outcome.media_keys.get("b.jpg").map(String::as_str),
            Some("mk-b")
        );
        assert!(outcome.item_errors.is_empty());
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 2);
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stage2_transport_unresolved_or_lookup_failure_is_not_restaged_under_force_upload() {
        let scenarios: Vec<Vec<Result<Option<String>, RpcError>>> = vec![
            vec![Ok(None)],
            vec![Err(RpcError::Transport {
                message: "lookup reset".to_owned(),
                is_timeout: false,
                url: None,
            })],
        ];
        for find_results in scenarios {
            let backend = MockRpcBackend::new();
            backend
                .commit_uploads_results
                .lock()
                .unwrap()
                .push(Err(transport_timeout()));
            *backend.find_hash_results.lock().unwrap() = find_results;
            let client = Client::with_backend("androidId=123", backend.as_backend())
                .with_retry_sleeps(false);
            let db = MemoryAlbumStore::default();
            let items = vec![UploadItem::new(
                "img.jpg",
                b"bytes".to_vec(),
                Some(123),
                Some(vec![1; 20]),
                None,
            )];

            let res = upload_batch_to_album(
                &client,
                BatchUploadRequest {
                    items: &items,
                    album_name: "Album A",
                    db: &db,
                    threads: 1,
                    max_upload_attempts: 2,
                    batch: 1,
                    force_upload: true,
                    stop_event: None,
                    staged: None,
                },
            )
            .unwrap();

            assert!(res.media_keys.is_empty());
            let err = &res.item_errors["img.jpg"];
            assert!(
                err.starts_with("commit-count-mismatch:"),
                "unexpected error: {err}"
            );
            // max_attempts=2 must not re-stage/re-upload under force_upload.
            assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 1);
            assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn split_subchunk_ambiguous_transport_and_wire_decode_resolve_by_hash() {
        let chunk = commit_items(&["a.jpg", "b.jpg", "c.jpg"]);
        for commit_err in [
            transport_timeout(),
            RpcError::WireDecode("garbage 200 body".to_owned()),
        ] {
            let backend = MockRpcBackend::new();
            backend
                .commit_uploads_results
                .lock()
                .unwrap()
                .push(Err(commit_err));
            backend
                .find_hash_results
                .lock()
                .unwrap()
                .extend([Ok(Some("key_b".to_owned())), Ok(Some("key_c".to_owned()))]);
            backend
                .commit_upload_results
                .lock()
                .unwrap()
                .push(Ok("mk-a".to_owned()));
            let client = Client::with_backend("androidId=123", backend.as_backend());

            let (committed, auth_err) = client.commit_chunk_fallback(&chunk, 1);

            assert!(auth_err.is_none());
            assert_eq!(committed.get("b.jpg").map(String::as_str), Some("key_b"));
            assert_eq!(committed.get("c.jpg").map(String::as_str), Some("key_c"));
            assert_eq!(committed.get("a.jpg").map(String::as_str), Some("mk-a"));
            assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
            assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn single_item_split_leaf_ambiguous_errors_recover_by_hash() {
        let chunk = commit_items(&["only.jpg"]);
        for leaf_err in ambiguous_commit_errors() {
            let backend = MockRpcBackend::new();
            backend
                .commit_upload_results
                .lock()
                .unwrap()
                .push(Err(leaf_err));
            backend
                .find_hash_results
                .lock()
                .unwrap()
                .push(Ok(Some("recovered".to_owned())));
            let client = Client::with_backend("androidId=123", backend.as_backend());

            let (committed, auth_err) = client.commit_chunk_fallback(&chunk, 1);

            assert!(auth_err.is_none());
            assert_eq!(
                committed.get("only.jpg").map(String::as_str),
                Some("recovered")
            );
            assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 0);
            assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn single_item_split_leaf_ambiguous_unresolved_carries_mismatch_prefix() {
        let items = vec![
            UploadItem::new("a.jpg", b"a".to_vec(), Some(1), None, None),
            UploadItem::new("b.jpg", b"b".to_vec(), Some(2), None, None),
        ];
        for leaf_err in ambiguous_commit_errors() {
            let backend = MockRpcBackend::new();
            // Non-transient top-level failure enters binary splitting; threads=1
            // visits leaf a.jpg before b.jpg.
            backend
                .commit_uploads_results
                .lock()
                .unwrap()
                .push(Err(RpcError::HttpStatus {
                    status: 400,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                }));
            backend
                .commit_upload_results
                .lock()
                .unwrap()
                .extend([Err(leaf_err), Ok("mk-b".to_owned())]);
            let client = Client::with_backend("androidId=123", backend.as_backend())
                .with_retry_sleeps(false);
            let staged = client.stage_upload(&items, 1, true, None).unwrap();

            let outcome = client.commit_staged_detailed(&staged, 1).unwrap();

            assert_eq!(
                outcome.media_keys.get("b.jpg").map(String::as_str),
                Some("mk-b")
            );
            let err = &outcome.item_errors["a.jpg"];
            assert!(
                err.starts_with("commit-count-mismatch:"),
                "unexpected error: {err}"
            );
            assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
            assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 2);
        }
    }

    #[test]
    fn auth_expiry_after_partial_commit_keeps_committed_keys() {
        let backend = MockRpcBackend::new();
        let ticket = || ScottyTicket {
            status: 1,
            session_token: Vec::new(),
            ..ScottyTicket::default()
        };
        backend.upload_results.lock().unwrap().extend([
            Ok(ticket()),
            Ok(ticket()),
            Err(RpcError::GoogleAuthExpired {
                message: "expired".to_owned(),
                status_code: Some(401),
            }),
        ]);
        backend
            .commit_uploads_results
            .lock()
            .unwrap()
            .push(Ok(vec![Some("mk-img1".to_owned()), None]));
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        let items = vec![
            UploadItem::new(
                "img1.jpg",
                b"one".to_vec(),
                Some(3),
                Some(vec![1; 20]),
                None,
            ),
            UploadItem::new(
                "img2.jpg",
                b"two".to_vec(),
                Some(3),
                Some(vec![2; 20]),
                None,
            ),
        ];
        let res = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album A",
                db: &db,
                threads: 1,
                max_upload_attempts: 2,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();

        assert_eq!(
            res.media_keys.get("img1.jpg").map(String::as_str),
            Some("mk-img1")
        );
        let img2_err = res.item_errors.get("img2.jpg").map_or("", String::as_str);
        assert!(img2_err.contains("expired"), "{img2_err}");
    }

    #[test]
    fn count_mismatch_resolves_committed_items_without_reuploading() {
        let backend = MockRpcBackend::new();
        backend.commit_uploads_results.lock().unwrap().push(Err(
            RpcError::BatchCommitCountMismatch {
                expected: 1,
                actual: 0,
            },
        ));
        backend
            .find_hash_results
            .lock()
            .unwrap()
            .push(Ok(Some("already-committed".to_owned())));
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        let items = vec![UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            Some(123),
            Some(vec![1; 20]),
            None,
        )];

        let res = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album A",
                db: &db,
                threads: 1,
                max_upload_attempts: 2,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();

        assert_eq!(
            res.media_keys.get("img.jpg").map(String::as_str),
            Some("already-committed")
        );
        assert!(res.item_errors.is_empty());
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn count_mismatch_unresolved_item_is_not_recommitted_in_the_same_run() {
        let backend = MockRpcBackend::new();
        backend.commit_uploads_results.lock().unwrap().push(Err(
            RpcError::BatchCommitCountMismatch {
                expected: 1,
                actual: 0,
            },
        ));
        // FIND_REMOTE_MEDIA finds nothing, so the item is rejected instead of re-staged.
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        let items = vec![UploadItem::new(
            "img.jpg",
            b"bytes".to_vec(),
            Some(123),
            Some(vec![1; 20]),
            None,
        )];

        let res = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album A",
                db: &db,
                threads: 1,
                max_upload_attempts: 2,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();

        assert!(res.media_keys.is_empty());
        assert!(
            res.item_errors["img.jpg"].starts_with("commit-count-mismatch:"),
            "unexpected error: {}",
            res.item_errors["img.jpg"]
        );
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn split_subchunk_count_mismatch_resolves_items_by_hash() {
        let backend = MockRpcBackend::new();
        backend.commit_uploads_results.lock().unwrap().push(Err(
            RpcError::BatchCommitCountMismatch {
                expected: 2,
                actual: 1,
            },
        ));
        backend
            .find_hash_results
            .lock()
            .unwrap()
            .push(Ok(Some("key_b".to_owned())));
        backend
            .find_hash_results
            .lock()
            .unwrap()
            .push(Ok(Some("key_c".to_owned())));
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let chunk = commit_items(&["a.jpg", "b.jpg", "c.jpg"]);

        let (committed, auth_err) = client.commit_chunk_fallback(&chunk, 2);
        assert!(auth_err.is_none());
        assert_eq!(committed.get("b.jpg").map(String::as_str), Some("key_b"));
        assert_eq!(committed.get("c.jpg").map(String::as_str), Some("key_c"));
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn upload_batch_retries_commit_409_without_reuploading_stage1_bytes() {
        let backend = MockRpcBackend::new();
        for _ in 0..2 {
            backend
                .commit_uploads_results
                .lock()
                .unwrap()
                .push(Err(RpcError::HttpStatus {
                    status: 409,
                    url: "https://photosdata-pa.googleapis.com/123/456".to_owned(),
                    body: String::new(),
                    retry_after: None,
                }));
        }
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryAlbumStore::default();
        let items = vec![
            UploadItem::new("a.jpg", b"aaa".to_vec(), Some(100), None, None),
            UploadItem::new("b.jpg", b"bbb".to_vec(), Some(101), None, None),
        ];

        let res = upload_batch_to_album(
            &client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album 409",
                db: &db,
                threads: 2,
                max_upload_attempts: 2,
                batch: 1,
                force_upload: true,
                stop_event: None,
                staged: None,
            },
        )
        .unwrap();

        assert_eq!(res.count, 2);
        assert!(res.item_errors.is_empty());
        // Stage 1 uploaded each item only once (not re-uploaded on 409 conflict).
        assert_eq!(backend.upload_calls.load(Ordering::SeqCst), 2);
        // Stage 2 retried commit_uploads twice on 409 and succeeded on the 3rd attempt.
        assert_eq!(backend.commit_uploads_calls.load(Ordering::SeqCst), 3);
        assert_eq!(backend.commit_upload_calls.load(Ordering::SeqCst), 0);

        // A previously staged batch must not even issue its first commit after Stop.
        let stop_backend = MockRpcBackend::new();
        stop_backend
            .commit_uploads_results
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 409,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }));
        let stop_client = Client::with_backend("androidId=123", stop_backend.as_backend())
            .with_retry_sleeps(false);
        let staged = stop_client.stage_upload(&items, 2, true, None).unwrap();
        let stop = StopEvent::new();
        stop.set();
        let stopped_res = upload_batch_to_album(
            &stop_client,
            BatchUploadRequest {
                items: &items,
                album_name: "Album 409 Stop",
                db: &db,
                threads: 2,
                max_upload_attempts: 2,
                batch: 2,
                force_upload: true,
                stop_event: Some(&stop),
                staged: Some(&w2g_gphotos::uploader::StagedBatch {
                    staged,
                    started_at: std::time::Instant::now(),
                }),
            },
        )
        .unwrap();
        assert_eq!(stopped_res.count, 0);
        assert_eq!(stop_backend.commit_uploads_calls.load(Ordering::SeqCst), 0);
        assert_eq!(stop_backend.commit_upload_calls.load(Ordering::SeqCst), 0);
        assert_eq!(stop_backend.commit_uploads_results.lock().unwrap().len(), 1);
    }
}
