//! Typed Google Photos RPC wire codecs built on `prost::Message` and `prost::encoding`.
//!
//! Key items: `UploadQuality`, `ScottyTicket`, `CommitItem`, `MediaItem`.

mod collections;
mod media;
mod upload;

use prost::Message;

use crate::proto::decode_lossy_utf8;

pub use crate::rpc::search_proto::{
    AutoCompleteCategory, AutoCompleteQuerySpec, SearchItemOwnership, SearchPredicateSpec,
    SearchQuerySpec, SearchSortOrder, encode_search_autocomplete_jspb_request,
    encode_search_items_jspb_request, encode_search_items_proto_request, encode_search_query_jspb,
    encode_search_query_proto,
};
pub use collections::{
    decode_create_album_response, decode_library_clusters, decode_library_page,
    encode_add_media_to_album_request, encode_cluster_filter, encode_create_album_request,
    encode_library_clusters_request, encode_library_page_request, encode_library_state_request,
    encode_rename_album_request, encode_special_category_filter,
};
pub use media::{
    decode_find_remote_media_response, encode_find_remote_media_request,
    encode_move_to_trash_request, encode_restore_from_trash_request, encode_set_archived_request,
    encode_set_caption_request, encode_set_favorite_request, encode_set_favorites_request,
};
pub use upload::{
    decode_batch_commit_upload_response, decode_commit_upload_response,
    decode_scotty_upload_response, encode_batch_commit_upload_request,
    encode_scotty_upload_response,
};

pub const UPLOAD_TIMESTAMP_NANOS: i64 = 46_000_000;
pub const COMMIT_FOOTER_BYTES: [u8; 2] = [1, 3];
pub const DEFAULT_DEVICE_MODEL: &str = "Pixel XL";
pub const DEFAULT_DEVICE_MAKE: &str = "Google";
pub const DEFAULT_ANDROID_API_VERSION: i64 = 28;
pub const DEFAULT_CLIENT_VERSION_CODE: i64 = 49_029_607;

/// Upload quality tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadQuality {
    Original,
    Saver,
}

impl UploadQuality {
    #[must_use]
    pub const fn code(self) -> i64 {
        match self {
            Self::Saver => 1,
            Self::Original => 3,
        }
    }
}

/// Decoded Scotty upload receipt returned after a raw `PUT` upload.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScottyTicket {
    pub status: i64,
    pub session_token: Vec<u8>,
    pub raw: Vec<u8>,
}

/// One Scotty-uploaded payload waiting to be committed to Google Photos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitItem {
    pub ticket: ScottyTicket,
    pub file_name: String,
    pub sha1_hash: Vec<u8>,
    pub upload_timestamp: Option<i64>,
    pub caption: Option<String>,
}

/// One media item returned by the Google Photos library sync RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaItem {
    pub photo_id: String,
    pub file_name: String,
    pub dedup_key: String,
}

/// One album ("collection") returned by the Google Photos library sync RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumItem {
    pub album_id: String,
    pub title: String,
    pub cover_photo_id: Option<String>,
}

/// Decoded library state or library page response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryPage {
    pub resume_token: String,
    pub items: Vec<MediaItem>,
    pub albums: Vec<AlbumItem>,
}

/// Decoded Google Photos utility/document cluster entry from `GET_LIBRARY_STATE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentCluster {
    pub title: String,
    pub filter_bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct Int64Field1 {
    #[prost(int64, optional, tag = "1")]
    value: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct StrField1 {
    #[prost(string, optional, tag = "1")]
    value: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct StrField2 {
    #[prost(string, optional, tag = "2")]
    value: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct BytesField1 {
    #[prost(bytes = "vec", optional, tag = "1")]
    value: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct LossyStrField1 {
    #[prost(bytes = "vec", repeated, tag = "1")]
    values: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct EmptyField1 {
    #[prost(message, optional, tag = "1")]
    empty: Option<()>,
}

pub(crate) fn current_unix_secs() -> i64 {
    w2g_core::datetime::now_unix_seconds()
}

fn last_non_empty_lossy(field: &LossyStrField1) -> Option<String> {
    field
        .values
        .iter()
        .rev()
        .map(|raw| decode_lossy_utf8(raw))
        .find(|s| !s.is_empty())
}
