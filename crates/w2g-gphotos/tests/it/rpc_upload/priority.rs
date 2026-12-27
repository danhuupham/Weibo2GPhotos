//! Upload integration tests: `priority`.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use tempfile::tempdir;
use w2g_core::logging::{LoggerInitOptions, setup_logging, shutdown_logging};
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::{Client, RpcBackend, UploadItem};
use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
use w2g_gphotos::uploader::{
    AlbumStore, AttachAlbumRequest, BatchUploadError, BatchUploadRequest, LibraryUploadRequest,
    attach_uploaded_items_to_album, dedup_keys_for, retry_upload_concurrency,
    upload_batch_to_album, upload_batch_to_album_detailed, upload_items_to_library,
};

use super::LoggingTestGuard;
use crate::support::{MemoryAlbumStore, MockRpcBackend};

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

    fn create_album(&self, _album_name: &str, _media_keys: &[String]) -> Result<String, RpcError> {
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

    fn set_favorites(&self, _dedup_keys: &[String], _is_favorite: bool) -> Result<(), RpcError> {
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
    let bg_handle = std::thread::spawn(move || bg_client.stage_upload(&bg_items, 2, true, None));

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
