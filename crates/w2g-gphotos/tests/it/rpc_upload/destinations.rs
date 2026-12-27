//! Upload integration tests: `destinations`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};

use w2g_core::pacing::RETRY_UPLOAD;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::{ALBUM_BATCH_SIZE, Client, UploadItem};
use w2g_gphotos::uploader::{
    AlbumStore, AttachAlbumRequest, BatchUploadRequest, LibraryUploadRequest, UploadResult,
    attach_uploaded_items_to_album, stage_batch_upload, upload_batch_to_album,
    upload_items_to_library,
};

use crate::support::{MemoryAlbumStore, MockRpcBackend, page_with_albums};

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
        .enforce_album_bindings([(("Album A".to_owned(), None), "verified_id".to_owned())].into())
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
        let original = scope.spawn(|| client.ensure_album_destination("A", None, "original", None));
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
            let result =
                client.ensure_album_destination("Album A", None, "shared_id", Some(&waiter_stop));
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
