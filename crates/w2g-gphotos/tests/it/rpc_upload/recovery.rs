//! Upload integration tests: `recovery`.

use std::sync::atomic::Ordering;

use w2g_core::shutdown::StopEvent;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::{Client, RpcBackend, UploadItem};
use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
use w2g_gphotos::uploader::{BatchUploadRequest, upload_batch_to_album};

use super::BinarySplitMockBackend;
use crate::support::{MemoryAlbumStore, MockRpcBackend};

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

    fn create_album(&self, _album_name: &str, _media_keys: &[String]) -> Result<String, RpcError> {
        Ok("album".to_owned())
    }

    fn add_media_to_album(&self, _album_id: &str, _media_keys: &[String]) -> Result<(), RpcError> {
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
    let transient_client = Client::with_backend("androidId=123", transient_backend.as_backend());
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
fn batch_commit_count_mismatch_is_not_recommitted_via_binary_split() {
    let backend = MockRpcBackend::new();
    backend
        .commit_uploads_results
        .lock()
        .unwrap()
        .push(Err(RpcError::BatchCommitCountMismatch {
            expected: 2,
            actual: 1,
        }));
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
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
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
    backend
        .commit_uploads_results
        .lock()
        .unwrap()
        .push(Err(RpcError::BatchCommitCountMismatch {
            expected: 1,
            actual: 0,
        }));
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
    backend
        .commit_uploads_results
        .lock()
        .unwrap()
        .push(Err(RpcError::BatchCommitCountMismatch {
            expected: 1,
            actual: 0,
        }));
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
    backend
        .commit_uploads_results
        .lock()
        .unwrap()
        .push(Err(RpcError::BatchCommitCountMismatch {
            expected: 2,
            actual: 1,
        }));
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
    let stop_client =
        Client::with_backend("androidId=123", stop_backend.as_backend()).with_retry_sleeps(false);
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
