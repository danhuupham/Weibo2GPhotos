//! Shared offline transport and RPC backend fakes for `w2g-gphotos` integration tests.

#![expect(dead_code, reason = "shared integration test support module")]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::{RpcBackend, encode_auth_pairs};
use w2g_gphotos::rpc::protocol::{AlbumItem, CommitItem, LibraryPage, ScottyTicket, UploadQuality};
use w2g_gphotos::rpc::transport::{HttpMethod, HttpResponse, REQUIRED_AUTH_KEYS, RpcTransport};
use w2g_gphotos::uploader::{AlbumStore, StoredShardTarget};

pub(crate) fn complete_auth_data() -> String {
    let pairs: Vec<(&str, &str)> = REQUIRED_AUTH_KEYS.iter().map(|&k| (k, "value")).collect();
    encode_auth_pairs(&pairs)
}

pub(crate) type TransportCall = (HttpMethod, String, Vec<(String, String)>, Vec<u8>);
pub(crate) type TransportHandler =
    Box<dyn FnMut(HttpMethod, &str, &[u8]) -> Result<HttpResponse, RpcError> + Send>;

#[derive(Default)]
pub(crate) struct MockTransport {
    pub(crate) calls: Mutex<Vec<TransportCall>>,
    pub(crate) timeouts: Mutex<Vec<Duration>>,
    handler: Mutex<Option<TransportHandler>>,
}

impl MockTransport {
    pub(crate) fn with_handler<F>(f: F) -> Arc<Self>
    where
        F: FnMut(HttpMethod, &str, &[u8]) -> Result<HttpResponse, RpcError> + Send + 'static,
    {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            timeouts: Mutex::new(Vec::new()),
            handler: Mutex::new(Some(Box::new(f))),
        })
    }
}

impl RpcTransport for MockTransport {
    fn execute(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        self.timeouts.lock().unwrap().push(timeout);
        self.calls.lock().unwrap().push((
            method,
            url.to_owned(),
            headers
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
            body.to_vec(),
        ));
        let mut guard = self.handler.lock().unwrap();
        if let Some(ref mut f) = *guard {
            f(method, url, body)
        } else {
            Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
            })
        }
    }
}

pub(crate) fn ok_resp(url: &str, body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status: 200,
        url: url.to_owned(),
        headers: Vec::new(),
        body,
    }
}

type CollectionPause = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

#[derive(Default)]
pub(crate) struct MockRpcBackend {
    pub(crate) upload_results: Mutex<Vec<Result<ScottyTicket, RpcError>>>,
    pub(crate) commit_uploads_results: Mutex<Vec<Result<Vec<Option<String>>, RpcError>>>,
    pub(crate) commit_upload_results: Mutex<Vec<Result<String, RpcError>>>,
    pub(crate) find_hash_results: Mutex<Vec<Result<Option<String>, RpcError>>>,
    pub(crate) create_album_results: Mutex<Vec<Result<String, RpcError>>>,
    pub(crate) add_media_results: Mutex<Vec<Result<(), RpcError>>>,
    pub(crate) library_pages: Mutex<Vec<Result<LibraryPage, RpcError>>>,
    pub(crate) set_caption_results: Mutex<Vec<Result<(), RpcError>>>,
    pub(crate) set_caption_by_key: Mutex<HashMap<String, Result<(), RpcError>>>,
    pub(crate) set_favorite_results: Mutex<Vec<Result<(), RpcError>>>,
    pub(crate) set_favorites_results: Mutex<Vec<Result<(), RpcError>>>,
    pub(crate) reorder_results: Mutex<Vec<Result<serde_json::Value, RpcError>>>,

    pub(crate) upload_calls: AtomicUsize,
    pub(crate) commit_uploads_calls: AtomicUsize,
    pub(crate) commit_upload_calls: AtomicUsize,
    pub(crate) collection_calls: AtomicUsize,
    collection_pause: Mutex<Option<CollectionPause>>,
    pub(crate) collection_delay_ms: AtomicUsize,
    pub(crate) inaccessible_album_ids: Mutex<HashSet<String>>,
    pub(crate) committed_captions: Mutex<Vec<(String, Option<String>)>>,
    pub(crate) create_album_calls: Mutex<Vec<(String, Vec<String>)>>,
    pub(crate) add_media_calls: Mutex<Vec<(String, Vec<String>)>>,
    pub(crate) set_caption_calls: Mutex<Vec<(String, String)>>,
    pub(crate) set_favorite_calls: Mutex<Vec<(String, bool)>>,
    pub(crate) set_favorites_calls: Mutex<Vec<(Vec<String>, bool)>>,
    pub(crate) reorder_calls: Mutex<Vec<(String, bool)>>,
}

impl MockRpcBackend {
    pub(crate) fn pause_next_collection(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, observed) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *self.collection_pause.lock().unwrap() = Some((entered, resume));
        (observed, release)
    }

    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn as_backend(self: &Arc<Self>) -> Arc<dyn RpcBackend> {
        Arc::<Self>::clone(self)
    }
}

fn pop_or_ok<T>(q: &Mutex<Vec<Result<T, RpcError>>>, default: T) -> Result<T, RpcError> {
    let mut guard = q.lock().unwrap();
    if guard.is_empty() {
        Ok(default)
    } else {
        guard.remove(0)
    }
}

impl RpcBackend for MockRpcBackend {
    fn find_remote_media_by_hash(&self, _sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        pop_or_ok(&self.find_hash_results, None)
    }

    fn upload_file(
        &self,
        _data: &[u8],
        _sha_hash_b64: &str,
        _file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.upload_calls.fetch_add(1, Ordering::SeqCst);
        pop_or_ok(
            &self.upload_results,
            ScottyTicket {
                status: 1,
                session_token: Vec::new(),
                ..ScottyTicket::default()
            },
        )
    }

    fn commit_upload(
        &self,
        item: &CommitItem,
        _quality: UploadQuality,
    ) -> Result<String, RpcError> {
        self.commit_upload_calls.fetch_add(1, Ordering::SeqCst);
        self.committed_captions
            .lock()
            .unwrap()
            .push((item.file_name.clone(), item.caption.clone()));
        pop_or_ok(
            &self.commit_upload_results,
            format!("mk-{}", item.file_name),
        )
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        _quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        self.commit_uploads_calls.fetch_add(1, Ordering::SeqCst);
        let mut caps = self.committed_captions.lock().unwrap();
        for item in items {
            caps.push((item.file_name.clone(), item.caption.clone()));
        }
        drop(caps);
        let default = items
            .iter()
            .enumerate()
            .map(|(i, _)| Some(format!("mk_{}", i + 1)))
            .collect();
        pop_or_ok(&self.commit_uploads_results, default)
    }

    fn create_album(&self, album_name: &str, media_keys: &[String]) -> Result<String, RpcError> {
        self.create_album_calls
            .lock()
            .unwrap()
            .push((album_name.to_owned(), media_keys.to_vec()));
        pop_or_ok(&self.create_album_results, "new_album_id".to_owned())
    }

    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        self.add_media_calls
            .lock()
            .unwrap()
            .push((album_media_key.to_owned(), media_keys.to_vec()));
        pop_or_ok(&self.add_media_results, ())
    }

    fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
        pop_or_ok(&self.library_pages, LibraryPage::default())
    }

    fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
        pop_or_ok(&self.library_pages, LibraryPage::default())
    }

    fn get_collection_page(
        &self,
        album_id: &str,
        _page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.collection_calls.fetch_add(1, Ordering::SeqCst);
        let pause = self.collection_pause.lock().unwrap().take();
        if let Some((entered, resume)) = pause {
            let _ = entered.send(());
            let _ = resume.recv_timeout(Duration::from_secs(10));
        }
        let delay = self.collection_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay as u64));
        }
        if self
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .contains(album_id)
        {
            return Err(RpcError::HttpStatus {
                status: 404,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            });
        }
        Ok(serde_json::json!([null, []]))
    }

    fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
        self.set_caption_calls
            .lock()
            .unwrap()
            .push((dedup_key.to_owned(), caption.to_owned()));
        let removed = self.set_caption_by_key.lock().unwrap().remove(dedup_key);
        if let Some(res) = removed {
            return res;
        }
        pop_or_ok(&self.set_caption_results, ())
    }

    fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
        self.set_favorite_calls
            .lock()
            .unwrap()
            .push((dedup_key.to_owned(), is_favorite));
        pop_or_ok(&self.set_favorite_results, ())
    }

    fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
        self.set_favorites_calls
            .lock()
            .unwrap()
            .push((dedup_keys.to_vec(), is_favorite));
        pop_or_ok(&self.set_favorites_results, ())
    }

    fn move_remote_media_to_trash(&self, _dedup_keys: &[String]) -> Result<(), RpcError> {
        Ok(())
    }

    fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        self.reorder_calls
            .lock()
            .unwrap()
            .push((album_id.to_owned(), descending));
        pop_or_ok(&self.reorder_results, serde_json::json!([]))
    }
}

#[derive(Default)]
pub(crate) struct MemoryAlbumStore {
    pub(crate) albums: Mutex<HashMap<String, String>>,
    pub(crate) shards: Mutex<HashMap<String, Vec<StoredShardTarget>>>,
    pub(crate) set_calls: Mutex<Vec<(String, String)>>,
    pub(crate) sorted_albums: Mutex<Vec<String>>,
    pub(crate) sorted_shards: Mutex<Vec<(String, i32)>>,
}

impl AlbumStore for MemoryAlbumStore {
    fn get_album_id(&self, album_name: &str) -> Result<Option<String>, RpcError> {
        Ok(self.albums.lock().unwrap().get(album_name).cloned())
    }

    fn set_album_id(&self, album_name: &str, album_id: &str) -> Result<(), RpcError> {
        self.albums
            .lock()
            .unwrap()
            .insert(album_name.to_owned(), album_id.to_owned());
        self.set_calls
            .lock()
            .unwrap()
            .push((album_name.to_owned(), album_id.to_owned()));
        Ok(())
    }

    fn mark_sorted(&self, album_name: &str) -> Result<(), RpcError> {
        self.sorted_albums
            .lock()
            .unwrap()
            .push(album_name.to_owned());
        Ok(())
    }

    fn get_album_shards(&self, album_name: &str) -> Result<Vec<StoredShardTarget>, RpcError> {
        Ok(self
            .shards
            .lock()
            .unwrap()
            .get(album_name)
            .cloned()
            .unwrap_or_default())
    }

    fn set_album_shard_id(
        &self,
        album_name: &str,
        start_year: i32,
        end_year: i32,
        album_id: &str,
        _sort_synced: bool,
    ) -> Result<(), RpcError> {
        let mut guard = self.shards.lock().unwrap();
        let entry = guard.entry(album_name.to_owned()).or_default();
        if let Some(existing) = entry.iter_mut().find(|s| s.start_year == start_year) {
            existing.end_year = end_year;
            album_id.clone_into(&mut existing.album_id);
        } else {
            entry.push(StoredShardTarget {
                start_year,
                end_year,
                album_id: album_id.to_owned(),
            });
            entry.sort_by_key(|s| s.start_year);
        }
        Ok(())
    }

    fn mark_shard_sorted(&self, album_name: &str, start_year: i32) -> Result<(), RpcError> {
        self.sorted_shards
            .lock()
            .unwrap()
            .push((album_name.to_owned(), start_year));
        Ok(())
    }
}

pub(crate) fn page_with_albums(albums: &[(&str, &str)]) -> LibraryPage {
    LibraryPage {
        resume_token: String::new(),
        items: Vec::new(),
        albums: albums
            .iter()
            .map(|(id, title)| AlbumItem {
                album_id: (*id).to_owned(),
                title: (*title).to_owned(),
                cover_photo_id: None,
            })
            .collect(),
    }
}
