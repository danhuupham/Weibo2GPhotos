//! Typed RPC backend trait decoupling [`Client`](crate::rpc::client::Client) from [`RpcApi`].

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::RpcError;
use crate::rpc::gate::PriorityGuard;
use crate::rpc::protocol::{CommitItem, DocumentCluster, LibraryPage, ScottyTicket, UploadQuality};
use crate::rpc::transport::RpcApi;

/// Typed RPC backend abstraction so [`Client`](crate::rpc::client::Client) can run against [`RpcApi`] or test mocks.
pub trait RpcBackend: Send + Sync {
    fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError>;
    fn upload_file(
        &self,
        data: &[u8],
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError>;
    /// Zero-copy Scotty upload accepting a shared buffer; defaults to [`Self::upload_file`].
    fn upload_file_shared(
        &self,
        data: &Arc<[u8]>,
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.upload_file(data, sha_hash_b64, file_size)
    }
    fn commit_upload(&self, item: &CommitItem, quality: UploadQuality) -> Result<String, RpcError>;
    fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError>;
    fn create_album(&self, album_name: &str, media_keys: &[String]) -> Result<String, RpcError>;
    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError>;
    fn get_library_state(&self, sync_token: &str) -> Result<LibraryPage, RpcError>;
    fn get_library_page_init(&self, resume_token: &str) -> Result<LibraryPage, RpcError>;
    fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError>;
    fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError>;
    fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError>;
    fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError>;

    fn search_items_jspb(&self, _args: &serde_json::Value) -> Result<serde_json::Value, RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn search_items_proto(&self, _proto_bytes: &[u8]) -> Result<Vec<u8>, RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn get_user_trash_page(
        &self,
        _page_token: Option<&str>,
    ) -> Result<serde_json::Value, RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn restore_remote_media_from_trash(&self, _dedup_keys: &[String]) -> Result<(), RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn set_archived(&self, _dedup_keys: &[String], _is_archived: bool) -> Result<(), RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn get_user_archive_page(
        &self,
        _page_token: Option<&str>,
        _page_size: usize,
    ) -> Result<serde_json::Value, RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn get_collection_page(
        &self,
        _album_id: &str,
        _page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    /// Observe the exact first collection page without transport retry or token replay.
    /// Deterministic custom backends may serve the observation from their existing fixture.
    fn observe_collection(&self, album_id: &str) -> Result<serde_json::Value, RpcError> {
        self.get_collection_page(album_id, "")
    }

    fn set_collection_cover(
        &self,
        _album_id: &str,
        _thumbnail_url: &str,
        _photo_id: &str,
        _dedup_key: &str,
    ) -> Result<serde_json::Value, RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn reorder_collection_by_timestamp(
        &self,
        _album_id: &str,
        _descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn remove_collections(&self, _album_ids: &[String]) -> Result<(), RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn remove_items_from_album(&self, _album_item_keys: &[String]) -> Result<(), RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn rename_album(&self, _album_key: &str, _new_name: &str) -> Result<(), RpcError> {
        Err(RpcError::Other("unimplemented in mock".to_owned()))
    }

    fn get_document_cluster_filters(&self) -> Result<HashMap<String, DocumentCluster>, RpcError> {
        Ok(HashMap::new())
    }

    /// Acquire priority mutation gate when backed by a real [`RpcApi`].
    fn enter_priority_scope(&self) -> Option<PriorityGuard<'_>> {
        None
    }
}

impl RpcBackend for RpcApi {
    fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        Self::find_remote_media_by_hash(self, sha1_hash)
    }

    fn upload_file(
        &self,
        data: &[u8],
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        Self::upload_file(self, data, sha_hash_b64, file_size)
    }

    fn upload_file_shared(
        &self,
        data: &Arc<[u8]>,
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        Self::upload_file_shared(self, data, sha_hash_b64, file_size)
    }

    fn commit_upload(&self, item: &CommitItem, quality: UploadQuality) -> Result<String, RpcError> {
        Self::commit_upload(self, item, quality, None, None)
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        Self::commit_uploads(self, items, quality, None, None)
    }

    fn create_album(&self, album_name: &str, media_keys: &[String]) -> Result<String, RpcError> {
        Self::create_album(self, album_name, media_keys)
    }

    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        Self::add_media_to_album(self, album_media_key, media_keys)
    }

    fn get_library_state(&self, sync_token: &str) -> Result<LibraryPage, RpcError> {
        Self::get_library_state(self, sync_token)
    }

    fn get_library_page_init(&self, resume_token: &str) -> Result<LibraryPage, RpcError> {
        Self::get_library_page_init(self, resume_token)
    }

    fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
        Self::set_item_caption(self, dedup_key, caption)
    }

    fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
        Self::set_favorite(self, dedup_key, is_favorite)
    }

    fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
        Self::set_favorites(self, dedup_keys, is_favorite)
    }

    fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        Self::move_remote_media_to_trash(self, dedup_keys)
    }

    fn search_items_jspb(&self, args: &serde_json::Value) -> Result<serde_json::Value, RpcError> {
        Self::search_items_jspb(self, args)
    }

    fn search_items_proto(&self, proto_bytes: &[u8]) -> Result<Vec<u8>, RpcError> {
        Self::search_items_proto(self, proto_bytes)
    }

    fn get_user_trash_page(&self, page_token: Option<&str>) -> Result<serde_json::Value, RpcError> {
        Self::get_user_trash_page(self, page_token)
    }

    fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        Self::restore_remote_media_from_trash(self, dedup_keys)
    }

    fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
        Self::set_archived(self, dedup_keys, is_archived)
    }

    fn get_user_archive_page(
        &self,
        page_token: Option<&str>,
        page_size: usize,
    ) -> Result<serde_json::Value, RpcError> {
        Self::get_user_archive_page(self, page_token, page_size)
    }

    fn get_collection_page(
        &self,
        album_id: &str,
        page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        Self::get_collection_page(self, album_id, page_token)
    }

    fn observe_collection(&self, album_id: &str) -> Result<serde_json::Value, RpcError> {
        Self::observe_collection(self, album_id)
    }

    fn set_collection_cover(
        &self,
        album_id: &str,
        thumbnail_url: &str,
        photo_id: &str,
        dedup_key: &str,
    ) -> Result<serde_json::Value, RpcError> {
        Self::set_collection_cover(self, album_id, thumbnail_url, photo_id, dedup_key)
    }

    fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        Self::reorder_collection_by_timestamp(self, album_id, descending)
    }

    fn remove_collections(&self, album_ids: &[String]) -> Result<(), RpcError> {
        Self::remove_collections(self, album_ids)
    }

    fn remove_items_from_album(&self, album_item_keys: &[String]) -> Result<(), RpcError> {
        Self::remove_items_from_album(self, album_item_keys)
    }

    fn rename_album(&self, album_key: &str, new_name: &str) -> Result<(), RpcError> {
        Self::rename_album(self, album_key, new_name)
    }

    fn get_document_cluster_filters(&self) -> Result<HashMap<String, DocumentCluster>, RpcError> {
        Self::get_document_cluster_filters(self)
    }

    fn enter_priority_scope(&self) -> Option<PriorityGuard<'_>> {
        Some(Self::priority_mutation(self))
    }
}
