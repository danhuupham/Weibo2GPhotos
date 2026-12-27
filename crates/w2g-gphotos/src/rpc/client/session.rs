use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};

use url::form_urlencoded;
use w2g_core::logging::{LogFieldValue, log_info, log_warn};

use super::{ALBUM_BATCH_SIZE, Client};
use crate::error::RpcError;
use crate::rpc::backend::RpcBackend;
use crate::rpc::gate::UploadConcurrencyGate;
use crate::rpc::protocol::LibraryPage;
use crate::rpc::transport::{DEFAULT_TIMEOUT_SECS, RpcApi, parse_language};

impl Client {
    /// Construct a client from `auth_data`.
    pub fn new(
        auth_data: &str,
        proxy: &str,
        language: &str,
        timeout_secs: Option<u64>,
    ) -> Result<Self, RpcError> {
        let resolved_auth = resolve_auth_data(auth_data)?;
        let lang = if language.is_empty() {
            let parsed = parse_language(&resolved_auth);
            if parsed.is_empty() {
                "en_US".to_owned()
            } else {
                parsed
            }
        } else {
            language.to_owned()
        };
        let timeout = timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        log_info(
            "rpc.client",
            Some("client_init"),
            &[("lang", LogFieldValue::from(lang.as_str()))],
            &format!("Language: {lang}"),
        );
        let api = Arc::new(RpcApi::new(&resolved_auth, proxy, &lang, timeout)?);
        Ok(Self {
            auth_data: resolved_auth,
            language: lang,
            timeout_secs: timeout,
            api,
            retry_sleeps_enabled: true,
            upload_gate: UploadConcurrencyGate::default(),
            remote_albums_cache: Mutex::new(None),
            verified_album_bindings: Mutex::new(None),
            album_binding_cv: Condvar::new(),
            cluster_filters_cache: Mutex::new(None),
        })
    }

    /// Construct a client backed by a custom [`RpcBackend`] (for tests).
    #[must_use]
    pub fn with_backend(auth_data: &str, backend: Arc<dyn RpcBackend>) -> Self {
        let lang = {
            let parsed = parse_language(auth_data);
            if parsed.is_empty() {
                "en_US".to_owned()
            } else {
                parsed
            }
        };
        Self {
            auth_data: auth_data.to_owned(),
            language: lang,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            api: backend,
            retry_sleeps_enabled: true,
            upload_gate: UploadConcurrencyGate::default(),
            remote_albums_cache: Mutex::new(None),
            verified_album_bindings: Mutex::new(None),
            album_binding_cv: Condvar::new(),
            cluster_filters_cache: Mutex::new(None),
        }
    }

    /// Enable or disable real retry backoff sleeps on this client (for deterministic tests).
    #[must_use]
    pub const fn with_retry_sleeps(mut self, enabled: bool) -> Self {
        self.retry_sleeps_enabled = enabled;
        self
    }

    /// Return whether retry helpers using this client should sleep between attempts.
    #[must_use]
    pub const fn retry_sleeps_enabled(&self) -> bool {
        self.retry_sleeps_enabled
    }

    pub fn set_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
        self.api.set_item_caption(dedup_key, caption)
    }

    pub fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
        self.api.set_favorite(dedup_key, is_favorite)
    }

    pub fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        for batch in dedup_keys.chunks(ALBUM_BATCH_SIZE) {
            self.api.set_favorites(batch, is_favorite)?;
        }
        Ok(())
    }

    pub fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        self.api.move_remote_media_to_trash(dedup_keys)
    }

    pub fn search_items_jspb(
        &self,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.search_items_jspb(args)
    }

    pub fn search_items_proto(&self, proto_bytes: &[u8]) -> Result<Vec<u8>, RpcError> {
        self.api.search_items_proto(proto_bytes)
    }

    pub fn get_user_trash_page(
        &self,
        page_token: Option<&str>,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.get_user_trash_page(page_token)
    }

    pub fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        self.api.restore_remote_media_from_trash(dedup_keys)
    }

    /// Archive (`is_archived = true`) or unarchive (`false`) media items by deduplication keys.
    pub fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let _guard = self.api.enter_priority_scope();
        self.api.set_archived(dedup_keys, is_archived)
    }

    /// Read one page of archived Google Photos items via `PhotosGetUserItems` (`sourceCode = 2`).
    pub fn get_user_archive_page(
        &self,
        page_token: Option<&str>,
        page_size: usize,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.get_user_archive_page(page_token, page_size)
    }

    pub fn get_collection_page(
        &self,
        album_id: &str,
        page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.get_collection_page(album_id, page_token)
    }

    pub fn set_collection_cover(
        &self,
        album_id: &str,
        thumbnail_url: &str,
        photo_id: &str,
        dedup_key: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.api
            .set_collection_cover(album_id, thumbnail_url, photo_id, dedup_key)
    }

    pub fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        self.api
            .reorder_collection_by_timestamp(album_id, descending)
    }

    pub fn remove_collections(&self, album_ids: &[String]) -> Result<(), RpcError> {
        self.api.remove_collections(album_ids)
    }

    /// Remove items from their album(s) by album-scoped item key (`arr[0]` of
    /// `PhotosGetCollection` rows). Photos survive in the library.
    pub fn remove_items_from_album(&self, album_item_keys: &[String]) -> Result<(), RpcError> {
        self.api.remove_items_from_album(album_item_keys)
    }

    /// Rename an album remotely by its album id/key. Idempotent.
    pub fn rename_album(&self, album_key: &str, new_name: &str) -> Result<(), RpcError> {
        self.api.rename_album(album_key, new_name)
    }

    pub(super) fn iter_library_pages(
        &self,
        max_pages: usize,
        mut visitor: impl FnMut(usize, &LibraryPage) -> Result<bool, RpcError>,
    ) -> Result<(), RpcError> {
        let first = self.api.get_library_state("")?;
        if !visitor(0, &first)? {
            return Ok(());
        }
        let mut resume_token = first.resume_token;
        let mut seen_tokens: HashSet<String> = HashSet::new();
        let mut pages = 0usize;
        while !resume_token.is_empty() && (max_pages == 0 || pages < max_pages) {
            if !seen_tokens.insert(resume_token.clone()) {
                log_warn(
                    "rpc.client",
                    Some("library_pagination_stopped"),
                    &[],
                    "Stopping library pagination: repeated resume token encountered.",
                );
                break;
            }
            pages += 1;
            let page = self.api.get_library_page_init(&resume_token)?;
            if !visitor(pages, &page)? {
                break;
            }
            resume_token = page.resume_token;
        }
        Ok(())
    }

    /// Resolve a mobile `media_key` from a 20-byte SHA-1 `dedup_key` via `FIND_REMOTE_MEDIA`.
    pub fn find_remote_media_by_dedup_key(
        &self,
        dedup_key: &str,
    ) -> Result<Option<String>, RpcError> {
        let Some(sha1) = crate::dedup::dedup_key_to_sha1_bytes(dedup_key) else {
            return Ok(None);
        };
        self.api
            .find_remote_media_by_hash(&sha1)
            .map(|opt| opt.filter(|k| !k.is_empty()))
    }

    /// Return `{file_name: dedup_key}` for library items up to `max_pages` init pages (0 = unlimited).
    pub fn list_library_dedup_keys(
        &self,
        max_pages: usize,
    ) -> Result<HashMap<String, String>, RpcError> {
        let mut keys = HashMap::new();
        self.iter_library_pages(max_pages, |_index, page| {
            for item in &page.items {
                if !item.file_name.is_empty() && !item.dedup_key.is_empty() {
                    keys.entry(item.file_name.clone())
                        .or_insert_with(|| item.dedup_key.clone());
                }
            }
            Ok(true)
        })?;
        Ok(keys)
    }
}

pub(super) fn resolve_auth_data(auth_data: &str) -> Result<String, RpcError> {
    if !auth_data.trim().is_empty() {
        return Ok(auth_data.to_owned());
    }
    Err(RpcError::InvalidAuthData(
        "`GP_AUTH_DATA` is not configured. Save it in Settings -> Accounts or run `weibo2gphotos auth set gp-auth`."
            .to_owned(),
    ))
}

/// Helper to build a `GP_AUTH_DATA` query string from pairs (for testing).
#[must_use]
pub fn encode_auth_pairs(pairs: &[(&str, &str)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}
