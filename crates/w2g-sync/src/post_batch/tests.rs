use crossbeam_channel::{bounded, unbounded};

use tempfile::TempDir;
use w2g_gphotos::rpc::client::RpcBackend;
use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};

use super::coordinator::CoordinatorState;
use super::*;
use crate::post_batch::pool::PoolCompletion;

struct NoopBackend;

impl RpcBackend for NoopBackend {
    fn find_remote_media_by_hash(&self, _sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        Ok(None)
    }
    fn upload_file(
        &self,
        _data: &[u8],
        _sha_hash_b64: &str,
        _file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        Err(RpcError::WireDecode("noop".to_owned()))
    }
    fn commit_upload(
        &self,
        _item: &CommitItem,
        _quality: UploadQuality,
    ) -> Result<String, RpcError> {
        Ok("mk".to_owned())
    }
    fn commit_uploads(
        &self,
        _items: &[CommitItem],
        _quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        Ok(Vec::new())
    }
    fn create_album(&self, _album_name: &str, _media_keys: &[String]) -> Result<String, RpcError> {
        Ok("ga".to_owned())
    }
    fn add_media_to_album(
        &self,
        _album_media_key: &str,
        _media_keys: &[String],
    ) -> Result<(), RpcError> {
        Ok(())
    }
    fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage {
            resume_token: String::new(),
            items: Vec::new(),
            albums: Vec::new(),
        })
    }
    fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage {
            resume_token: String::new(),
            items: Vec::new(),
            albums: Vec::new(),
        })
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
fn drain_completions_aborts_coordinator_on_disconnected_pool() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap());
    let gp_client = Arc::new(GPhotosClient::with_backend(
        "test-auth",
        Arc::new(NoopBackend),
    ));
    let cfg = WorkerConfig {
        gp_client,
        db,
        stop_event: None,
        force_event: None,
        upload_ceiling: 1,
        startup_metadata: None,
        on_fatal_auth: None,
    };
    let (meta_tx, _meta_rx) = unbounded();
    let (trash_tx, _trash_rx) = unbounded();
    let (wake_tx, _wake_rx) = bounded(1);
    let shared = SharedControl {
        meta_tx: Mutex::new(Some(meta_tx)),
        trash_tx: Mutex::new(Some(trash_tx)),
        wake_tx,
        closed: AtomicBool::new(false),
        abort: AtomicBool::new(false),
        auth_failed: AtomicBool::new(false),
        auth_error: Mutex::new(None),
        blocked_destinations: Mutex::default(),
        pending_count: AtomicUsize::new(1),
    };
    let (completion_tx, completion_rx) = unbounded::<PoolCompletion>();
    drop(completion_tx);

    let mut state = CoordinatorState::new();
    state.trash_in_flight = 1;
    assert!(!shared.should_abort());
    state.drain_completions(&cfg, &shared, &completion_rx);
    assert!(shared.should_abort());
}
