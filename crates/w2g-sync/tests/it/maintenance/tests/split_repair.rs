use super::*;

struct LateInject {
    collection_id: String,
    photo_id: String,
    dedup_key: String,
    db_path: std::path::PathBuf,
    album_name: String,
    uid: String,
    pid: String,
    post_id: String,
    year: i32,
    media_key: String,
}

pub(super) struct SplitMockBackend {
    collections: Mutex<HashMap<String, Vec<(String, String)>>>,
    page_size: usize,
    page_override: Option<(&'static str, &'static str, Value)>,
    clear_after_listing: Option<&'static str>,
    ignore_removals: bool,
    stop_after_removal: Option<Arc<StopEvent>>,
    late_inject: Mutex<Option<LateInject>>,
    hash_to_mk: Mutex<HashMap<Vec<u8>, String>>,
    covers: Mutex<HashMap<String, String>>,
    created: Mutex<Vec<(String, String, Vec<String>)>>,
    add_media_results: Mutex<std::collections::VecDeque<Result<(), RpcError>>>,
    add_media_calls: Mutex<Vec<(String, usize)>>,
    reordered: Mutex<Vec<(String, bool)>>,
    set_covers: Mutex<Vec<(String, String)>>,
    pub(super) removed: Mutex<Vec<Vec<String>>>,
    removed_items: Mutex<Vec<String>>,
    pub(super) library_albums: Mutex<Vec<w2g_gphotos::rpc::protocol::AlbumItem>>,
    next_id: AtomicUsize,
}

impl SplitMockBackend {
    pub(super) fn new() -> Self {
        Self {
            collections: Mutex::new(HashMap::new()),
            page_size: usize::MAX,
            page_override: None,
            clear_after_listing: None,
            ignore_removals: false,
            stop_after_removal: None,
            late_inject: Mutex::new(None),
            hash_to_mk: Mutex::new(HashMap::new()),
            covers: Mutex::new(HashMap::new()),
            created: Mutex::new(Vec::new()),
            add_media_results: Mutex::new(std::collections::VecDeque::new()),
            add_media_calls: Mutex::new(Vec::new()),
            reordered: Mutex::new(Vec::new()),
            set_covers: Mutex::new(Vec::new()),
            removed: Mutex::new(Vec::new()),
            removed_items: Mutex::new(Vec::new()),
            library_albums: Mutex::new(Vec::new()),
            next_id: AtomicUsize::new(1),
        }
    }
}

const DIGEST_2020: &[u8; 20] = b"0123456789abcdef0120";

fn mock_collection_entry(album: &str, mk: &str) -> (String, String) {
    // Album item IDs are collection-specific, but a photo keeps its dedup key.
    let dk = if mk == "mk-2020-rec" {
        w2g_gphotos::dedup::sha1_bytes_to_dedup_key(DIGEST_2020)
    } else {
        mk.strip_prefix("mk-")
            .map_or_else(|| format!("dk-for-{mk}"), |rest| format!("dk-{rest}"))
    };
    (format!("{album}-pid-{mk}"), dk)
}

impl RpcBackend for SplitMockBackend {
    fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        Ok(self.hash_to_mk.lock().unwrap().get(sha1_hash).cloned())
    }
    fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
        Ok(ScottyTicket::default())
    }
    fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
        Ok(String::new())
    }
    fn commit_uploads(
        &self,
        _: &[CommitItem],
        _: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        Ok(Vec::new())
    }
    fn create_album(&self, album_name: &str, media_keys: &[String]) -> Result<String, RpcError> {
        let id = format!("new-alb-{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        let items: Vec<(String, String)> = media_keys
            .iter()
            .map(|mk| mock_collection_entry(&id, mk))
            .collect();
        self.collections.lock().unwrap().insert(id.clone(), items);
        self.created
            .lock()
            .unwrap()
            .push((album_name.to_owned(), id.clone(), media_keys.to_vec()));
        // Simulate a concurrent sync attach landing in an old collection
        // (and settling in the DB) while the repair runs unlocked.
        let inject = self.late_inject.lock().unwrap().take();
        if let Some(inject) = inject {
            let mut collections = self.collections.lock().unwrap();
            collections
                .entry(inject.collection_id.clone())
                .or_default()
                .push((inject.photo_id.clone(), inject.dedup_key.clone()));
            drop(collections);
            let inject_db = SyncDatabase::open(&inject.db_path).unwrap();
            let mut rec = PhotoRecord::new(&inject.pid, &inject.post_id, PhotoStatus::Uploaded);
            rec.taken_ts = Some(
                w2g_core::datetime::display_year_start_unix_secs(inject.year).unwrap() as f64
                    + 100.0,
            );
            rec.media_key = Some(inject.media_key.clone());
            rec.dedup_key = Some(inject.dedup_key.clone());
            let post_ids = vec![inject.post_id.clone()];
            let posts = vec![PostRecord::new(&inject.post_id)];
            inject_db
                .photos
                .record_batch_sync(
                    &inject.uid,
                    1,
                    &post_ids,
                    &[rec],
                    Some(&inject.album_name),
                    &posts,
                )
                .unwrap();
        }
        Ok(id)
    }
    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        self.add_media_calls
            .lock()
            .unwrap()
            .push((album_media_key.to_owned(), media_keys.len()));
        let scripted = self.add_media_results.lock().unwrap().pop_front();
        if let Some(res) = scripted {
            res?;
        }
        let mut guard = self.collections.lock().unwrap();
        let entry = guard.entry(album_media_key.to_owned()).or_default();
        for mk in media_keys {
            entry.push(mock_collection_entry(album_media_key, mk));
        }
        Ok(())
    }
    fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage {
            albums: self.library_albums.lock().unwrap().clone(),
            ..LibraryPage::default()
        })
    }
    fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }
    fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
        Ok(())
    }
    fn move_remote_media_to_trash(&self, _: &[String]) -> Result<(), RpcError> {
        Ok(())
    }
    fn get_collection_page(&self, album_id: &str, token: &str) -> Result<Value, RpcError> {
        if let Some((id, page, response)) = &self.page_override
            && (album_id, token) == (*id, *page)
        {
            return Ok(response.clone());
        }
        let mut guard = self.collections.lock().unwrap();
        let Some(items) = guard.get_mut(album_id) else {
            return Err(RpcError::HttpStatus {
                status: 404,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            });
        };
        let start = if token.is_empty() {
            0
        } else {
            token.parse::<usize>().unwrap()
        };
        let end = start.saturating_add(self.page_size).min(items.len());
        let next = (end < items.len()).then(|| end.to_string());
        let arr_items: Vec<Value> = items[start..end]
            .iter()
            .map(|(mk, dk)| json!([mk, ["https://lh3/t"], "100", dk]))
            .collect();
        if next.is_none() && self.clear_after_listing == Some(album_id) {
            items.clear();
        }
        let mut info = vec![Value::Null; 41];
        if let Some(cov) = self.covers.lock().unwrap().get(album_id) {
            info[40] = json!(cov);
        }
        Ok(json!([null, arr_items, next, info]))
    }
    fn set_collection_cover(
        &self,
        album_id: &str,
        _: &str,
        photo_id: &str,
        _: &str,
    ) -> Result<Value, RpcError> {
        self.set_covers
            .lock()
            .unwrap()
            .push((album_id.to_owned(), photo_id.to_owned()));
        Ok(json!([]))
    }
    fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<Value, RpcError> {
        self.reordered
            .lock()
            .unwrap()
            .push((album_id.to_owned(), descending));
        Ok(json!([]))
    }
    fn remove_collections(&self, album_ids: &[String]) -> Result<(), RpcError> {
        self.removed.lock().unwrap().push(album_ids.to_vec());
        Ok(())
    }
    fn remove_items_from_album(&self, album_item_keys: &[String]) -> Result<(), RpcError> {
        self.removed_items
            .lock()
            .unwrap()
            .extend(album_item_keys.iter().cloned());
        if self.ignore_removals {
            return Ok(());
        }
        let mut collections = self.collections.lock().unwrap();
        for entries in collections.values_mut() {
            entries.retain(|(photo_id, _)| !album_item_keys.contains(photo_id));
        }
        if let Some(stop) = &self.stop_after_removal {
            stop.set();
        }
        Ok(())
    }
}

include!("split_repair/year_plans.inc.rs");
include!("split_repair/repair_destinations.inc.rs");
include!("split_repair/rebalance.inc.rs");
include!("split_repair/repair_membership.inc.rs");
include!("split_repair/repair_capacity.inc.rs");
include!("split_repair/journal_reuse.inc.rs");
