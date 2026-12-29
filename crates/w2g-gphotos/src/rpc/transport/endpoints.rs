use std::collections::HashMap;
use std::sync::Arc;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};

use super::http::PROTO_CONTENT_TYPE;
use super::{HttpMethod, HttpResponse, RpcApi, UploadPayload, upload_timeout_for_bytes};
use crate::error::{RpcError, redact_error_urls};
use crate::rpc::protocol::{
    CommitItem, DocumentCluster, LibraryPage, ScottyTicket, UploadQuality, current_unix_secs,
    decode_batch_commit_upload_response, decode_commit_upload_response,
    decode_create_album_response, decode_find_remote_media_response, decode_library_clusters,
    decode_library_page, decode_scotty_upload_response, encode_add_media_to_album_request,
    encode_batch_commit_upload_request, encode_create_album_request,
    encode_find_remote_media_request, encode_library_clusters_request, encode_library_page_request,
    encode_library_state_request, encode_move_to_trash_request, encode_rename_album_request,
    encode_restore_from_trash_request, encode_set_archived_request, encode_set_caption_request,
    encode_set_favorite_request, encode_set_favorites_request,
};

pub const AUTH_TOKEN_URL: &str = "https://android.googleapis.com/auth";
pub const SCOTTY_UPLOAD_URL: &str =
    "https://photos.googleapis.com/data/upload/uploadmedia/interactive";

pub const COMMIT_UPLOAD_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/16538846908252377752";

pub const SET_CAPTION_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/1552790390512470739";

pub const CREATE_ALBUM_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/8386163679468898444";

pub const RENAME_ALBUM_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/16466587394238175348";

pub const FIND_REMOTE_MEDIA_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/5084965799730810217";

pub const MOVE_TO_TRASH_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/17490284929287180316";

pub const ADD_MEDIA_TO_ALBUM_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/484917746253879292";

pub const GET_LIBRARY_STATE_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/18047484249733410717";

pub const SET_FAVORITE_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/5144645502632292153";

pub const SET_ARCHIVED_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/6715446385130606868";

pub const PHOTOS_FE_SEARCH_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosSearchItems";
pub const PHOTOS_FE_SEARCH_USER_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosSearchUserItems";
pub const PHOTOS_FE_GET_SEARCH_AUTOCOMPLETE_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetSearchAutoComplete";
pub const PHOTOS_FE_GET_USER_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetUserItems";
pub const PHOTOS_FE_GET_USER_TRASH_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetUserTrash";
pub const PHOTOS_FE_GET_COLLECTION_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetCollection";
pub const PHOTOS_FE_SET_COLLECTION_COVER_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosSetCollectionCover";
pub const PHOTOS_FE_REORDER_COLLECTION_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosReorderCollection";
pub const PHOTOS_FE_REMOVE_COLLECTIONS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosRemoveCollections";
pub const PHOTOS_FE_REMOVE_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosRemoveItems";

/// Configurable endpoint URLs (defaults to production Google Photos endpoints).
#[derive(Debug, Clone)]
pub struct ApiEndpoints {
    pub auth_token_url: String,
    pub scotty_upload_url: String,
    pub commit_upload_url: String,
    pub set_caption_url: String,
    pub create_album_url: String,
    pub rename_album_url: String,
    pub find_remote_media_url: String,
    pub move_to_trash_url: String,
    pub add_media_to_album_url: String,
    pub get_library_state_url: String,
    pub set_favorite_url: String,
    pub set_archived_url: String,
    pub search_items_url: String,
    pub get_user_items_url: String,
    pub get_user_trash_url: String,
    pub get_collection_url: String,
    pub set_collection_cover_url: String,
    pub reorder_collection_url: String,
    pub remove_collections_url: String,
    pub remove_items_url: String,
}

impl Default for ApiEndpoints {
    fn default() -> Self {
        Self {
            auth_token_url: AUTH_TOKEN_URL.to_owned(),
            scotty_upload_url: SCOTTY_UPLOAD_URL.to_owned(),
            commit_upload_url: COMMIT_UPLOAD_URL.to_owned(),
            set_caption_url: SET_CAPTION_URL.to_owned(),
            create_album_url: CREATE_ALBUM_URL.to_owned(),
            rename_album_url: RENAME_ALBUM_URL.to_owned(),
            find_remote_media_url: FIND_REMOTE_MEDIA_URL.to_owned(),
            move_to_trash_url: MOVE_TO_TRASH_URL.to_owned(),
            add_media_to_album_url: ADD_MEDIA_TO_ALBUM_URL.to_owned(),
            get_library_state_url: GET_LIBRARY_STATE_URL.to_owned(),
            set_favorite_url: SET_FAVORITE_URL.to_owned(),
            set_archived_url: SET_ARCHIVED_URL.to_owned(),
            search_items_url: PHOTOS_FE_SEARCH_ITEMS_URL.to_owned(),
            get_user_items_url: PHOTOS_FE_GET_USER_ITEMS_URL.to_owned(),
            get_user_trash_url: PHOTOS_FE_GET_USER_TRASH_URL.to_owned(),
            get_collection_url: PHOTOS_FE_GET_COLLECTION_URL.to_owned(),
            set_collection_cover_url: PHOTOS_FE_SET_COLLECTION_COVER_URL.to_owned(),
            reorder_collection_url: PHOTOS_FE_REORDER_COLLECTION_URL.to_owned(),
            remove_collections_url: PHOTOS_FE_REMOVE_COLLECTIONS_URL.to_owned(),
            remove_items_url: PHOTOS_FE_REMOVE_ITEMS_URL.to_owned(),
        }
    }
}

impl RpcApi {
    /// Check the library for a remote media item matching `sha1_hash` (20 raw bytes).
    pub fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        let payload = encode_find_remote_media_request(sha1_hash)?;
        let resp = self.post_proto(&self.endpoints.find_remote_media_url, &payload, false)?;
        decode_find_remote_media_response(&resp.body)
    }

    fn send_upload_file(
        &self,
        payload: UploadPayload<'_>,
        sha_hash_b64: &str,
        file_size: usize,
        token: &str,
    ) -> Result<HttpResponse, RpcError> {
        let bearer = format!("Bearer {token}");
        let goog_hash = format!("sha1={sha_hash_b64}");
        let content_length = file_size.to_string();
        let headers = [
            ("Accept-Encoding", "gzip"),
            ("Accept-Language", self.language.as_str()),
            ("User-Agent", self.user_agent.as_str()),
            (AUTHORIZATION.as_str(), bearer.as_str()),
            (CONTENT_TYPE.as_str(), "application/octet-stream"),
            ("X-Goog-Hash", goog_hash.as_str()),
            ("X-Goog-Upload-Command", "upload, finalize"),
            ("X-Goog-Upload-Protocol", "raw"),
            ("X-Upload-Content-Length", content_length.as_str()),
        ];

        let timeout = upload_timeout_for_bytes(file_size, self.timeout);
        // Never retry PUT (Scotty upload): a response timeout can follow a server-side write.
        let res = match payload {
            UploadPayload::Borrowed(data) => self.transport.execute(
                HttpMethod::Put,
                &self.endpoints.scotty_upload_url,
                &headers,
                data,
                timeout,
            ),
            UploadPayload::Shared(data) => self.transport.execute_shared(
                HttpMethod::Put,
                &self.endpoints.scotty_upload_url,
                &headers,
                data,
                timeout,
            ),
        };
        res.map_err(|mut err| {
            redact_error_urls(&mut err);
            err
        })
    }

    fn upload_file_payload<'a>(
        &self,
        make_payload: impl Fn() -> UploadPayload<'a>,
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        let resp = self.send_with_fresh_token(|token| {
            self.send_upload_file(make_payload(), sha_hash_b64, file_size, token)
        })?;
        if let Err(mut err) = self.check_authenticated_response(&resp) {
            redact_error_urls(&mut err);
            return Err(err);
        }
        decode_scotty_upload_response(&resp.body)
    }

    /// Upload media bytes to Scotty in one raw 1-RTT `PUT` request (0 retries).
    pub fn upload_file(
        &self,
        data: &[u8],
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.upload_file_payload(|| UploadPayload::Borrowed(data), sha_hash_b64, file_size)
    }

    /// Upload a shared media buffer to Scotty without copying its bytes (0 retries).
    pub fn upload_file_shared(
        &self,
        data: &Arc<[u8]>,
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.upload_file_payload(
            || UploadPayload::Shared(Arc::clone(data)),
            sha_hash_b64,
            file_size,
        )
    }

    /// Commit a single Scotty-uploaded item and return its resulting media key.
    pub fn commit_upload(
        &self,
        item: &CommitItem,
        quality: UploadQuality,
        make: Option<&str>,
        model: Option<&str>,
    ) -> Result<String, RpcError> {
        let payload = encode_batch_commit_upload_request(
            std::slice::from_ref(item),
            quality,
            model.unwrap_or(&self.model),
            make.unwrap_or(&self.make),
            self.android_api_version,
        )?;
        let resp = {
            let _guard = self.priority_mutation();
            self.post_proto_commit(&self.endpoints.commit_upload_url, &payload)?
        };
        decode_commit_upload_response(&resp.body)
    }

    /// Commit a batch of Scotty-uploaded items in one RPC, preserving order.
    pub fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
        make: Option<&str>,
        model: Option<&str>,
    ) -> Result<Vec<Option<String>>, RpcError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let payload = encode_batch_commit_upload_request(
            items,
            quality,
            model.unwrap_or(&self.model),
            make.unwrap_or(&self.make),
            self.android_api_version,
        )?;
        let resp = {
            let _guard = self.priority_mutation();
            self.post_proto_commit(&self.endpoints.commit_upload_url, &payload)?
        };
        decode_batch_commit_upload_response(&resp.body, items.len())
    }

    /// Move remote media items to the trash using deduplication keys.
    pub fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_move_to_trash_request(
            dedup_keys,
            self.client_version_code,
            self.android_api_version,
        )?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.move_to_trash_url, &payload, false)?;
        Ok(())
    }

    /// Create a new album and fill it with `media_keys` (0 HTTP retries).
    pub fn create_album(
        &self,
        album_name: &str,
        media_keys: &[String],
    ) -> Result<String, RpcError> {
        let payload = encode_create_album_request(
            album_name,
            media_keys,
            current_unix_secs(),
            &self.model,
            &self.make,
            self.android_api_version,
        )?;
        let resp = {
            let _guard = self.priority_mutation();
            self.post_proto(&self.endpoints.create_album_url, &payload, true)?
        };
        decode_create_album_response(&resp.body)
    }

    /// Rename an album (change its title). Idempotent: setting the same title again is harmless.
    pub fn rename_album(&self, album_key: &str, new_name: &str) -> Result<(), RpcError> {
        let payload = encode_rename_album_request(album_key, new_name)?;
        let _guard = self.priority_mutation();
        self.post_proto(&self.endpoints.rename_album_url, &payload, true)?;
        Ok(())
    }

    /// Add `media_keys` to an existing album.
    pub fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        let payload = encode_add_media_to_album_request(
            album_media_key,
            media_keys,
            current_unix_secs(),
            &self.model,
            &self.make,
            self.android_api_version,
        )?;
        let _guard = self.priority_mutation();
        self.post_proto(&self.endpoints.add_media_to_album_url, &payload, true)?;
        Ok(())
    }

    /// Fetch the library state (`sync_token = ""` for initial sync).
    pub fn get_library_state(&self, sync_token: &str) -> Result<LibraryPage, RpcError> {
        let payload = encode_library_state_request(sync_token)?;
        let resp = self.post_proto(&self.endpoints.get_library_state_url, &payload, true)?;
        decode_library_page(&resp.body)
    }

    /// Fetch a page of the library state during initial-sync pagination.
    pub fn get_library_page_init(&self, resume_token: &str) -> Result<LibraryPage, RpcError> {
        let payload = encode_library_page_request(resume_token)?;
        let resp = self.post_proto(&self.endpoints.get_library_state_url, &payload, true)?;
        decode_library_page(&resp.body)
    }

    /// Fetch utility/document collection filter descriptors from `GET_LIBRARY_STATE`.
    pub fn get_document_cluster_filters(
        &self,
    ) -> Result<HashMap<String, DocumentCluster>, RpcError> {
        let payload = encode_library_clusters_request()?;
        let resp = self.post_proto(&self.endpoints.get_library_state_url, &payload, true)?;
        decode_library_clusters(&resp.body)
    }

    /// Set the caption of a single item.
    pub fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
        let payload = encode_set_caption_request(dedup_key, caption)?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.set_caption_url, &payload, true)?;
        Ok(())
    }

    /// Set or clear the favorite flag of a single item.
    pub fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
        let payload = encode_set_favorite_request(dedup_key, is_favorite)?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.set_favorite_url, &payload, true)?;
        Ok(())
    }

    /// Set or clear the favorite flag of multiple items in one RPC.
    pub fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_set_favorites_request(dedup_keys, is_favorite)?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.set_favorite_url, &payload, true)?;
        Ok(())
    }

    /// Execute a JSPB-encoded `PhotosSearchItems` call (keyword search; single-attempt for 1-to-1 `RpcBudget` accounting).
    pub fn search_items_jspb(
        &self,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb_with_retry(&self.endpoints.search_items_url, args, false)
    }

    /// Execute a binary-Protobuf `PhotosSearchItems` call (utility collections; single-attempt for 1-to-1 `RpcBudget` accounting).
    pub fn search_items_proto(&self, proto_bytes: &[u8]) -> Result<Vec<u8>, RpcError> {
        let resp = self.post_rpc(
            &self.endpoints.search_items_url,
            PROTO_CONTENT_TYPE,
            proto_bytes,
            true,
            false,
        )?;
        Ok(resp.body)
    }

    /// Read one page of the Google Photos trash bin via `PhotosGetUserTrash`.
    pub fn get_user_trash_page(
        &self,
        page_token: Option<&str>,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.get_user_trash_url,
            &serde_json::json!([page_token]),
        )
    }

    /// Restore remote media items from the Google Photos trash bin using deduplication keys.
    pub fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_restore_from_trash_request(
            dedup_keys,
            self.client_version_code,
            self.android_api_version,
        )?;
        self.post_proto(&self.endpoints.move_to_trash_url, &payload, false)?;
        Ok(())
    }

    /// Archive (`is_archived = true`) or unarchive (`false`) media items via `PhotosSetArchiveState`.
    pub fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_set_archived_request(dedup_keys, is_archived)?;
        self.post_proto(&self.endpoints.set_archived_url, &payload, false)?;
        Ok(())
    }

    /// Read one page of archived Google Photos items via `PhotosGetUserItems` (`sourceCode = 2`).
    pub fn get_user_archive_page(
        &self,
        page_token: Option<&str>,
        page_size: usize,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.get_user_items_url,
            &serde_json::json!([
                page_token,
                serde_json::Value::Null,
                page_size,
                serde_json::Value::Null,
                1,
                2
            ]),
        )
    }

    /// Read one page of items and album metadata from `PhotosGetCollection`.
    pub fn get_collection_page(
        &self,
        album_id: &str,
        page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        let tok = (!page_token.is_empty()).then_some(page_token);
        self.post_jspb(
            &self.endpoints.get_collection_url,
            &serde_json::json!([
                album_id,
                tok,
                serde_json::Value::Null,
                serde_json::Value::Null,
                1
            ]),
        )
    }

    /// Observe only the exact first collection page; leave throttling to the caller.
    pub fn observe_collection(&self, album_id: &str) -> Result<serde_json::Value, RpcError> {
        self.post_jspb_once(
            &self.endpoints.get_collection_url,
            &serde_json::json!([album_id, null, null, null, 1]),
        )
    }

    /// Set the cover photo of an album via `PhotosSetCollectionCover`.
    pub fn set_collection_cover(
        &self,
        album_id: &str,
        thumbnail_url: &str,
        photo_id: &str,
        dedup_key: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.set_collection_cover_url,
            &serde_json::json!([
                album_id,
                serde_json::Value::Null,
                thumbnail_url,
                [[photo_id], dedup_key]
            ]),
        )
    }

    /// Set persistent album sort order by capture/timestamp via `PhotosReorderCollection`.
    pub fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.reorder_collection_url,
            &serde_json::json!([
                album_id,
                serde_json::Value::Null,
                4,
                serde_json::Value::Null,
                serde_json::Value::Null,
                serde_json::Value::Null,
                serde_json::Value::Null,
                [2, descending]
            ]),
        )
    }

    /// Delete one or more collections (albums) via `PhotosRemoveCollections`.
    pub fn remove_collections(&self, album_ids: &[String]) -> Result<(), RpcError> {
        if album_ids.is_empty() {
            return Ok(());
        }
        let _ = self.post_jspb(
            &self.endpoints.remove_collections_url,
            &serde_json::json!([album_ids]),
        )?;
        Ok(())
    }

    /// Remove items from their album(s) via `PhotosRemoveItems`.
    /// `album_item_keys` are the album-scoped item keys (`arr[0]` of `PhotosGetCollection`
    /// rows), not library media keys; the photos themselves survive in the library.
    /// Verified live on a throwaway album: item vanishes from the collection read-back
    /// while remaining findable in the library by dedup key.
    pub fn remove_items_from_album(&self, album_item_keys: &[String]) -> Result<(), RpcError> {
        if album_item_keys.is_empty() {
            return Ok(());
        }
        let _ = self.post_jspb(
            &self.endpoints.remove_items_url,
            &serde_json::json!([album_item_keys]),
        )?;
        Ok(())
    }
}
