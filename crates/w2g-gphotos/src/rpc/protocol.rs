//! Typed Google Photos RPC wire codecs built on `prost::Message` and `prost::encoding`.
//!
//! Key items: `UploadQuality`, `ScottyTicket`, `CommitItem`, `MediaItem`.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use prost::bytes::{Buf, BufMut};
use prost::encoding::{
    DecodeContext, WireType, bytes as proto_bytes, decode_key, message as proto_message, skip_field,
};
use prost::{DecodeError, Message};
use w2g_core::logging::{LogFieldValue, log_warn};

use crate::dedup::sha1_bytes_to_dedup_key;
use crate::error::RpcError;
use crate::proto::{ProtoWriter, WireKind, decode_lossy_utf8, map_decode};
use crate::rpc::library_masks::{
    LIB_OUTER_2, LIB_PAGE_AFTER_TOKEN, LIB_PAGE_BEFORE_TOKEN, LIB_STATE_AFTER_TOKEN,
    LIB_STATE_BEFORE_TOKEN, LIB_STATE_SECTION_3,
};
pub use crate::rpc::search_proto::{
    AutoCompleteCategory, AutoCompleteQuerySpec, SearchItemOwnership, SearchPredicateSpec,
    SearchQuerySpec, SearchSortOrder, encode_search_autocomplete_jspb_request,
    encode_search_items_jspb_request, encode_search_items_proto_request, encode_search_query_jspb,
    encode_search_query_proto,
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

#[derive(Clone, PartialEq, Message)]
struct DeviceInfoWire {
    #[prost(string, optional, tag = "3")]
    model: Option<String>,
    #[prost(string, optional, tag = "4")]
    make: Option<String>,
    #[prost(int64, optional, tag = "5")]
    android_api_version: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct ScottyTicketWire {
    #[prost(int64, optional, tag = "1")]
    status: Option<i64>,
    #[prost(bytes = "vec", optional, tag = "2")]
    session_token: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct CommitTimestampWire {
    #[prost(int64, optional, tag = "1")]
    seconds: Option<i64>,
    #[prost(int64, optional, tag = "2")]
    nanos: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct CommitEntryReq {
    #[prost(bytes = "vec", optional, tag = "1")]
    ticket: Option<Vec<u8>>,
    #[prost(string, optional, tag = "2")]
    file_name: Option<String>,
    #[prost(bytes = "vec", optional, tag = "3")]
    sha1_hash: Option<Vec<u8>>,
    #[prost(message, optional, tag = "4")]
    timestamp: Option<CommitTimestampWire>,
    #[prost(int64, optional, tag = "7")]
    quality: Option<i64>,
    #[prost(int64, optional, tag = "10")]
    upload_flag: Option<i64>,
    #[prost(string, optional, tag = "20")]
    caption: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct BatchCommitUploadReq {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<CommitEntryReq>,
    #[prost(message, optional, tag = "2")]
    device: Option<DeviceInfoWire>,
    #[prost(bytes = "vec", optional, tag = "3")]
    footer: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct CommitEntryResp {
    #[prost(message, repeated, tag = "3")]
    media: Vec<LossyStrField1>,
}

#[derive(Clone, PartialEq, Message)]
struct CommitUploadResp {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<CommitEntryResp>,
}

#[derive(Clone, PartialEq, Message)]
struct FindRemoteMediaQuery {
    #[prost(message, optional, tag = "1")]
    sha1: Option<BytesField1>,
    #[prost(message, optional, tag = "2")]
    mask: Option<()>,
}

#[derive(Clone, PartialEq, Message)]
struct FindRemoteMediaReq {
    #[prost(message, optional, tag = "1")]
    query: Option<FindRemoteMediaQuery>,
}

#[derive(Clone, PartialEq, Message)]
struct FindRemoteMediaRespL3 {
    #[prost(message, optional, tag = "2")]
    inner: Option<LossyStrField1>,
}

#[derive(Clone, PartialEq, Message)]
struct FindRemoteMediaRespL2 {
    #[prost(message, optional, tag = "2")]
    inner: Option<FindRemoteMediaRespL3>,
}

#[derive(Clone, PartialEq, Message)]
struct FindRemoteMediaResp {
    #[prost(message, optional, tag = "1")]
    inner: Option<FindRemoteMediaRespL2>,
}

#[derive(Clone, PartialEq, Message)]
struct CreateAlbumMediaKeyEntry {
    #[prost(message, optional, tag = "1")]
    inner: Option<StrField1>,
}

#[derive(Clone, PartialEq, Message)]
struct CreateAlbumReq {
    #[prost(string, optional, tag = "1")]
    album_name: Option<String>,
    #[prost(int64, optional, tag = "2")]
    now_sec: Option<i64>,
    #[prost(int64, optional, tag = "3")]
    mode: Option<i64>,
    #[prost(message, repeated, tag = "4")]
    media_keys: Vec<CreateAlbumMediaKeyEntry>,
    #[prost(message, optional, tag = "6")]
    mask: Option<()>,
    #[prost(message, optional, tag = "7")]
    flag: Option<Int64Field1>,
    #[prost(message, optional, tag = "8")]
    device: Option<DeviceInfoWire>,
}

#[derive(Clone, PartialEq, Message)]
struct RenameAlbumReq {
    #[prost(string, optional, tag = "1")]
    album_key: Option<String>,
    #[prost(string, optional, tag = "2")]
    new_name: Option<String>,
    #[prost(int64, optional, tag = "3")]
    field3: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct CreateAlbumResp {
    #[prost(message, optional, tag = "1")]
    inner: Option<LossyStrField1>,
}

#[derive(Clone, PartialEq, Message)]
struct AddMediaToAlbumReq {
    #[prost(string, repeated, tag = "1")]
    media_keys: Vec<String>,
    #[prost(string, optional, tag = "2")]
    album_media_key: Option<String>,
    #[prost(message, optional, tag = "5")]
    flag: Option<Int64Field1>,
    #[prost(message, optional, tag = "6")]
    device: Option<DeviceInfoWire>,
    #[prost(int64, optional, tag = "7")]
    now_sec: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct SetCaptionReq {
    #[prost(string, optional, tag = "2")]
    caption: Option<String>,
    #[prost(string, optional, tag = "3")]
    dedup_key: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct FavoriteMaskInner {
    #[prost(message, optional, tag = "19")]
    field19: Option<()>,
}

#[derive(Clone, PartialEq, Message)]
struct FavoriteMaskOuter {
    #[prost(message, optional, tag = "1")]
    inner: Option<FavoriteMaskInner>,
}

#[derive(Clone, PartialEq, Message)]
struct SetFavoriteReq {
    #[prost(message, repeated, tag = "1")]
    items: Vec<StrField2>,
    #[prost(message, optional, tag = "2")]
    action: Option<Int64Field1>,
    #[prost(message, optional, tag = "3")]
    mask: Option<FavoriteMaskOuter>,
}

#[derive(Clone, PartialEq, Message)]
struct DeleteItemsMaskInner {
    #[prost(message, optional, tag = "2")]
    field2: Option<()>,
    #[prost(message, optional, tag = "3")]
    field3: Option<EmptyField1>,
    #[prost(message, optional, tag = "4")]
    field4: Option<()>,
    #[prost(message, optional, tag = "5")]
    field5: Option<EmptyField1>,
}

#[derive(Clone, PartialEq, Message)]
struct DeleteItemsMaskOuter {
    #[prost(message, optional, tag = "4")]
    inner: Option<DeleteItemsMaskInner>,
}

#[derive(Clone, PartialEq, Message)]
struct DeleteItemsClientDetails {
    #[prost(int64, optional, tag = "1")]
    client_version_code: Option<i64>,
    #[prost(string, optional, tag = "2")]
    android_api_version: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct DeleteItemsClientInfo {
    #[prost(int64, optional, tag = "1")]
    platform: Option<i64>,
    #[prost(message, optional, tag = "2")]
    details: Option<DeleteItemsClientDetails>,
}

#[derive(Clone, PartialEq, Message)]
struct DeleteItemsReq {
    #[prost(int64, optional, tag = "2")]
    action: Option<i64>,
    #[prost(string, repeated, tag = "3")]
    dedup_keys: Vec<String>,
    #[prost(int64, optional, tag = "4")]
    scope: Option<i64>,
    #[prost(message, optional, tag = "8")]
    mask: Option<DeleteItemsMaskOuter>,
    #[prost(message, optional, tag = "9")]
    client_info: Option<DeleteItemsClientInfo>,
}

#[derive(Clone, PartialEq, Message)]
struct SetArchivedItem {
    #[prost(string, optional, tag = "1")]
    dedup_key: Option<String>,
    #[prost(message, optional, tag = "2")]
    action: Option<Int64Field1>,
}

#[derive(Clone, PartialEq, Message)]
struct SetArchivedReq {
    #[prost(message, repeated, tag = "1")]
    items: Vec<SetArchivedItem>,
    #[prost(int64, optional, tag = "3")]
    flag: Option<i64>,
}

/// Custom `Message` for media item field 2 so non-length-delimited field 21 values are skipped safely.
#[derive(Debug, Clone, Default, PartialEq)]
struct MediaItemBodyWire {
    file_name: Vec<u8>,
    sha1: Option<BytesField1>,
    dedup_containers: Vec<Vec<u8>>,
}

impl Message for MediaItemBodyWire {
    fn encode_raw(&self, buf: &mut impl BufMut) {
        if !self.file_name.is_empty() {
            proto_bytes::encode(4, &self.file_name, buf);
        }
        if let Some(sha1) = &self.sha1 {
            proto_message::encode(13, sha1, buf);
        }
        for raw in &self.dedup_containers {
            proto_bytes::encode(21, raw, buf);
        }
    }

    fn merge_field(
        &mut self,
        tag: u32,
        wire_type: WireType,
        buf: &mut impl Buf,
        ctx: DecodeContext,
    ) -> Result<(), DecodeError> {
        match tag {
            4 => proto_bytes::merge(wire_type, &mut self.file_name, buf, ctx),
            13 => proto_message::merge(
                wire_type,
                self.sha1.get_or_insert_with(BytesField1::default),
                buf,
                ctx,
            ),
            21 if wire_type == WireType::LengthDelimited => {
                let mut raw = Vec::new();
                proto_bytes::merge(wire_type, &mut raw, buf, ctx)?;
                self.dedup_containers.push(raw);
                Ok(())
            }
            _ => skip_field(wire_type, tag, buf, ctx),
        }
    }

    fn encoded_len(&self) -> usize {
        let mut len = 0;
        if !self.file_name.is_empty() {
            len += proto_bytes::encoded_len(4, &self.file_name);
        }
        if let Some(sha1) = &self.sha1 {
            len += proto_message::encoded_len(13, sha1);
        }
        for raw in &self.dedup_containers {
            len += proto_bytes::encoded_len(21, raw);
        }
        len
    }

    fn clear(&mut self) {
        self.file_name.clear();
        self.sha1 = None;
        self.dedup_containers.clear();
    }
}

#[derive(Clone, PartialEq, Message)]
struct MediaItemWire {
    #[prost(bytes = "vec", tag = "1")]
    photo_id: Vec<u8>,
    #[prost(message, optional, tag = "2")]
    body: Option<MediaItemBodyWire>,
}

#[derive(Clone, PartialEq, Message)]
struct AlbumItemBodyWire {
    #[prost(bytes = "vec", tag = "5")]
    title: Vec<u8>,
    #[prost(message, optional, tag = "17")]
    cover: Option<BytesField1>,
}

#[derive(Clone, PartialEq, Message)]
struct AlbumItemWire {
    #[prost(bytes = "vec", tag = "1")]
    album_id: Vec<u8>,
    #[prost(message, optional, tag = "2")]
    body: Option<AlbumItemBodyWire>,
}

#[derive(Clone, PartialEq, Message)]
struct LibraryPageRootWire {
    #[prost(bytes = "vec", tag = "1")]
    resume_token: Vec<u8>,
    #[prost(message, repeated, tag = "2")]
    items: Vec<MediaItemWire>,
    #[prost(message, repeated, tag = "3")]
    albums: Vec<AlbumItemWire>,
}

#[derive(Clone, PartialEq, Message)]
struct LibraryPageRespWire {
    #[prost(message, optional, tag = "1")]
    root: Option<LibraryPageRootWire>,
}

/// Custom `Message` for cluster root so non-length-delimited field 10 entries are skipped cleanly.
#[derive(Debug, Clone, Default, PartialEq)]
struct LibraryClustersRootWire {
    raw_entries: Vec<Vec<u8>>,
}

impl Message for LibraryClustersRootWire {
    fn encode_raw(&self, buf: &mut impl BufMut) {
        for raw in &self.raw_entries {
            proto_bytes::encode(10, raw, buf);
        }
    }

    fn merge_field(
        &mut self,
        tag: u32,
        wire_type: WireType,
        buf: &mut impl Buf,
        ctx: DecodeContext,
    ) -> Result<(), DecodeError> {
        if tag == 10 && wire_type == WireType::LengthDelimited {
            let mut raw = Vec::new();
            proto_bytes::merge(wire_type, &mut raw, buf, ctx)?;
            self.raw_entries.push(raw);
            Ok(())
        } else {
            skip_field(wire_type, tag, buf, ctx)
        }
    }

    fn encoded_len(&self) -> usize {
        self.raw_entries
            .iter()
            .map(|raw| proto_bytes::encoded_len(10, raw))
            .sum()
    }

    fn clear(&mut self) {
        self.raw_entries.clear();
    }
}

#[derive(Clone, PartialEq, Message)]
struct LibraryClustersRespWire {
    #[prost(message, optional, tag = "1")]
    root: Option<LibraryClustersRootWire>,
}

pub(crate) fn current_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(secs).unwrap_or(i64::MAX)
}

fn device_info_wire(model: &str, make: &str, android_api_version: i64) -> DeviceInfoWire {
    DeviceInfoWire {
        model: Some(model.to_owned()),
        make: Some(make.to_owned()),
        android_api_version: Some(android_api_version),
    }
}

fn encode_scotty_ticket_bytes(ticket: &ScottyTicket) -> Vec<u8> {
    if !ticket.raw.is_empty() {
        return ticket.raw.clone();
    }
    ScottyTicketWire {
        status: Some(ticket.status),
        session_token: (!ticket.session_token.is_empty()).then(|| ticket.session_token.clone()),
    }
    .encode_to_vec()
}

fn last_non_empty_lossy(field: &LossyStrField1) -> Option<String> {
    field
        .values
        .iter()
        .rev()
        .map(|raw| decode_lossy_utf8(raw))
        .find(|s| !s.is_empty())
}

/// Encode a Scotty upload response into wire bytes (used for testing).
pub fn encode_scotty_upload_response(ticket: &ScottyTicket) -> Result<Vec<u8>, RpcError> {
    Ok(encode_scotty_ticket_bytes(ticket))
}

/// Decode a Scotty upload response into a typed [`ScottyTicket`].
pub fn decode_scotty_upload_response(body: &[u8]) -> Result<ScottyTicket, RpcError> {
    if body.is_empty() {
        return Err(RpcError::UploadRejected(
            "Google Photos returned an empty upload response".to_owned(),
        ));
    }
    let wire = map_decode(ScottyTicketWire::decode(body))?;
    Ok(ScottyTicket {
        status: wire.status.unwrap_or(0),
        session_token: wire.session_token.unwrap_or_default(),
        raw: body.to_vec(),
    })
}

/// Encode a single- or multi-item `COMMIT_UPLOAD` RPC request preserving `items` order.
pub fn encode_batch_commit_upload_request(
    items: &[CommitItem],
    quality: UploadQuality,
    model: &str,
    make: &str,
    android_api_version: i64,
) -> Result<Vec<u8>, RpcError> {
    let entries = items
        .iter()
        .map(|item| {
            let ts = item
                .upload_timestamp
                .filter(|&v| v != 0)
                .unwrap_or_else(current_unix_secs);
            CommitEntryReq {
                ticket: Some(encode_scotty_ticket_bytes(&item.ticket)),
                file_name: Some(item.file_name.clone()),
                sha1_hash: Some(item.sha1_hash.clone()),
                timestamp: Some(CommitTimestampWire {
                    seconds: Some(ts),
                    nanos: Some(UPLOAD_TIMESTAMP_NANOS),
                }),
                quality: Some(quality.code()),
                upload_flag: Some(1),
                // Field 20 writes Google Photos' editable Description, unlike embedded XMP/IPTC.
                caption: item
                    .caption
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            }
        })
        .collect();
    let req = BatchCommitUploadReq {
        entries,
        device: Some(device_info_wire(model, make, android_api_version)),
        footer: Some(COMMIT_FOOTER_BYTES.to_vec()),
    };
    Ok(req.encode_to_vec())
}

fn commit_entry_key(entry: &CommitEntryResp) -> Option<String> {
    entry.media.iter().rev().find_map(last_non_empty_lossy)
}

/// Decode a single-item commit response into the created media key.
pub fn decode_commit_upload_response(body: &[u8]) -> Result<String, RpcError> {
    let resp = map_decode(CommitUploadResp::decode(body))?;
    resp.entries
        .last()
        .and_then(commit_entry_key)
        .ok_or_else(|| RpcError::UploadRejected("File upload rejected by api".to_owned()))
}

/// Decode a batch commit response into ordered optional media keys.
pub fn decode_batch_commit_upload_response(
    body: &[u8],
    expected_count: usize,
) -> Result<Vec<Option<String>>, RpcError> {
    let resp = map_decode(CommitUploadResp::decode(body))?;
    let keys: Vec<Option<String>> = resp.entries.iter().map(commit_entry_key).collect();
    if keys.len() != expected_count {
        return Err(RpcError::BatchCommitCountMismatch {
            expected: expected_count,
            actual: keys.len(),
        });
    }
    Ok(keys)
}

/// Encode a `FIND_REMOTE_MEDIA` lookup request for a 20-byte SHA-1 hash.
pub fn encode_find_remote_media_request(sha1_hash: &[u8]) -> Result<Vec<u8>, RpcError> {
    let req = FindRemoteMediaReq {
        query: Some(FindRemoteMediaQuery {
            sha1: Some(BytesField1 {
                value: Some(sha1_hash.to_vec()),
            }),
            mask: Some(()),
        }),
    };
    Ok(req.encode_to_vec())
}

/// Decode a `FIND_REMOTE_MEDIA` response into an optional remote media key.
pub fn decode_find_remote_media_response(body: &[u8]) -> Result<Option<String>, RpcError> {
    let resp = map_decode(FindRemoteMediaResp::decode(body))?;
    Ok(resp
        .inner
        .and_then(|l2| l2.inner)
        .and_then(|l3| l3.inner)
        .and_then(|leaf| last_non_empty_lossy(&leaf)))
}

/// Encode a `CREATE_ALBUM` RPC request.
pub fn encode_create_album_request(
    album_name: &str,
    media_keys: &[String],
    now_sec: i64,
    model: &str,
    make: &str,
    android_api_version: i64,
) -> Result<Vec<u8>, RpcError> {
    // Mode 1 requires an initial media batch. Mode 2 creates an empty destination.
    if media_keys.is_empty() {
        return Ok(CreateAlbumReq {
            album_name: Some(album_name.to_owned()),
            mode: Some(2),
            ..CreateAlbumReq::default()
        }
        .encode_to_vec());
    }
    let req = CreateAlbumReq {
        album_name: Some(album_name.to_owned()),
        now_sec: Some(now_sec),
        mode: Some(1),
        media_keys: media_keys
            .iter()
            .map(|key| CreateAlbumMediaKeyEntry {
                inner: Some(StrField1 {
                    value: Some(key.clone()),
                }),
            })
            .collect(),
        mask: Some(()),
        flag: Some(Int64Field1 { value: Some(3) }),
        device: Some(device_info_wire(model, make, android_api_version)),
    };
    Ok(req.encode_to_vec())
}

/// Encode a `RENAME_ALBUM` RPC request (`field3` is the constant `1` in observed clients).
pub fn encode_rename_album_request(album_key: &str, new_name: &str) -> Result<Vec<u8>, RpcError> {
    let req = RenameAlbumReq {
        album_key: Some(album_key.to_owned()),
        new_name: Some(new_name.to_owned()),
        field3: Some(1),
    };
    Ok(req.encode_to_vec())
}

/// Decode a `CREATE_ALBUM` RPC response into the created album id.
pub fn decode_create_album_response(body: &[u8]) -> Result<String, RpcError> {
    let resp = map_decode(CreateAlbumResp::decode(body))?;
    resp.inner
        .as_ref()
        .and_then(last_non_empty_lossy)
        .ok_or_else(|| {
            RpcError::Other("Google Photos returned no album id in create_album".to_owned())
        })
}

/// Encode an `ADD_MEDIA_TO_ALBUM` RPC request.
pub fn encode_add_media_to_album_request(
    album_media_key: &str,
    media_keys: &[String],
    now_sec: i64,
    model: &str,
    make: &str,
    android_api_version: i64,
) -> Result<Vec<u8>, RpcError> {
    let req = AddMediaToAlbumReq {
        media_keys: media_keys.to_vec(),
        album_media_key: Some(album_media_key.to_owned()),
        flag: Some(Int64Field1 { value: Some(2) }),
        device: Some(device_info_wire(model, make, android_api_version)),
        now_sec: Some(now_sec),
    };
    Ok(req.encode_to_vec())
}

/// Encode a `SET_CAPTION` RPC request.
pub fn encode_set_caption_request(dedup_key: &str, caption: &str) -> Result<Vec<u8>, RpcError> {
    let req = SetCaptionReq {
        caption: Some(caption.to_owned()),
        dedup_key: Some(dedup_key.to_owned()),
    };
    Ok(req.encode_to_vec())
}

fn encode_favorite_items(items: Vec<StrField2>, is_favorite: bool) -> Vec<u8> {
    SetFavoriteReq {
        items,
        action: Some(Int64Field1 {
            value: Some(if is_favorite { 1 } else { 2 }),
        }),
        mask: Some(FavoriteMaskOuter {
            inner: Some(FavoriteMaskInner { field19: Some(()) }),
        }),
    }
    .encode_to_vec()
}

/// Encode a single-item `SET_FAVORITE` RPC request.
pub fn encode_set_favorite_request(
    dedup_key: &str,
    is_favorite: bool,
) -> Result<Vec<u8>, RpcError> {
    Ok(encode_favorite_items(
        vec![StrField2 {
            value: Some(dedup_key.to_owned()),
        }],
        is_favorite,
    ))
}

/// Encode a batched `SET_FAVORITE` RPC request.
pub fn encode_set_favorites_request(
    dedup_keys: &[String],
    is_favorite: bool,
) -> Result<Vec<u8>, RpcError> {
    let items = dedup_keys
        .iter()
        .map(|dk| StrField2 {
            value: Some(dk.clone()),
        })
        .collect();
    Ok(encode_favorite_items(items, is_favorite))
}

fn encode_delete_items_request(
    action: i64,
    scope: i64,
    include_trash_mask_tail: bool,
    dedup_keys: &[String],
    client_version_code: i64,
    android_api_version: i64,
) -> Vec<u8> {
    DeleteItemsReq {
        action: Some(action),
        dedup_keys: dedup_keys.to_vec(),
        scope: Some(scope),
        mask: Some(DeleteItemsMaskOuter {
            inner: Some(DeleteItemsMaskInner {
                field2: Some(()),
                field3: Some(EmptyField1 { empty: Some(()) }),
                field4: include_trash_mask_tail.then_some(()),
                field5: include_trash_mask_tail.then_some(EmptyField1 { empty: Some(()) }),
            }),
        }),
        client_info: Some(DeleteItemsClientInfo {
            platform: Some(5),
            details: Some(DeleteItemsClientDetails {
                client_version_code: Some(client_version_code),
                android_api_version: Some(android_api_version.to_string()),
            }),
        }),
    }
    .encode_to_vec()
}

/// Encode a `MOVE_TO_TRASH` RPC request.
pub fn encode_move_to_trash_request(
    dedup_keys: &[String],
    client_version_code: i64,
    android_api_version: i64,
) -> Result<Vec<u8>, RpcError> {
    Ok(encode_delete_items_request(
        1,
        1,
        true,
        dedup_keys,
        client_version_code,
        android_api_version,
    ))
}

/// Encode a `RESTORE_FROM_TRASH` (`PhotosDeleteItems` action=3, scope=2) RPC request.
pub fn encode_restore_from_trash_request(
    dedup_keys: &[String],
    client_version_code: i64,
    android_api_version: i64,
) -> Result<Vec<u8>, RpcError> {
    Ok(encode_delete_items_request(
        3,
        2,
        false,
        dedup_keys,
        client_version_code,
        android_api_version,
    ))
}

/// Encode a `PhotosSetArchiveState` RPC request (`action = 1` archive, `action = 2` unarchive).
pub fn encode_set_archived_request(
    dedup_keys: &[String],
    is_archived: bool,
) -> Result<Vec<u8>, RpcError> {
    let action = if is_archived { 1 } else { 2 };
    let req = SetArchivedReq {
        items: dedup_keys
            .iter()
            .map(|dk| SetArchivedItem {
                dedup_key: Some(dk.clone()),
                action: Some(Int64Field1 {
                    value: Some(action),
                }),
            })
            .collect(),
        flag: Some(1),
    };
    Ok(req.encode_to_vec())
}

/// Encode a `GET_LIBRARY_STATE` request with `sync_token` in field `1->6`.
pub fn encode_library_state_request(sync_token: &str) -> Result<Vec<u8>, RpcError> {
    let mut w = ProtoWriter::with_capacity(1240);
    w.write_message(1, |m1| {
        m1.write_spec_fields(LIB_STATE_BEFORE_TOKEN)?;
        m1.write_str(6, sync_token)?;
        m1.write_spec_fields(LIB_STATE_AFTER_TOKEN)
    })?;
    w.write_spec_node(2, &LIB_OUTER_2)?;
    Ok(w.into_bytes())
}

/// Encode a `GET_LIBRARY_PAGE_INIT` request with `resume_token` in field `1->4`.
pub fn encode_library_page_request(resume_token: &str) -> Result<Vec<u8>, RpcError> {
    let mut w = ProtoWriter::with_capacity(1100);
    w.write_message(1, |m1| {
        m1.write_spec_fields(LIB_PAGE_BEFORE_TOKEN)?;
        m1.write_str(4, resume_token)?;
        m1.write_spec_fields(LIB_PAGE_AFTER_TOKEN)
    })?;
    w.write_spec_node(2, &LIB_OUTER_2)?;
    Ok(w.into_bytes())
}

fn read_dedup_container(mut buf: &[u8]) -> Result<Option<String>, RpcError> {
    let mut entries: Vec<(u32, usize, Option<String>)> = Vec::new();
    let ctx = DecodeContext::default();
    while buf.has_remaining() {
        let (field, wire_type) = map_decode(decode_key(&mut buf))?;
        let wire = WireKind::from_wire_type(wire_type)?;
        let mut top = field;
        while top >= 10 {
            top /= 10;
        }
        if top != 1 {
            map_decode(skip_field(wire_type, field, &mut buf, ctx.clone()))?;
            continue;
        }
        // Only printable byte strings are dedup-key candidates; a numeric field with the same
        // field number must not shadow the real key on a higher-numbered string field.
        let val = match wire {
            WireKind::Bytes => {
                let mut raw = Vec::new();
                map_decode(proto_bytes::merge(
                    wire_type,
                    &mut raw,
                    &mut buf,
                    ctx.clone(),
                ))?;
                std::str::from_utf8(&raw)
                    .ok()
                    .filter(|s| !s.is_empty() && !s.bytes().any(|b| b < 0x20 || b == 0x7f))
                    .map(str::to_owned)
            }
            WireKind::Varint | WireKind::Fixed64 | WireKind::Fixed32 => {
                map_decode(skip_field(wire_type, field, &mut buf, ctx.clone()))?;
                continue;
            }
        };
        if let Some((_, count, existing)) = entries.iter_mut().find(|(f, _, _)| *f == field) {
            *count += 1;
            *existing = None;
        } else {
            entries.push((field, 1, val));
        }
    }
    Ok(entries
        .into_iter()
        .filter_map(|(field, count, val)| {
            (count == 1)
                .then(|| val.filter(|s| !s.is_empty()).map(|s| (field, s)))
                .flatten()
        })
        .min_by_key(|(field, _)| *field)
        .map(|(_, s)| s))
}

fn media_item_from_wire(wire: MediaItemWire) -> Result<MediaItem, RpcError> {
    let photo_id = decode_lossy_utf8(&wire.photo_id);
    if photo_id.is_empty() {
        return Err(RpcError::Other("Error parsing photo_id".to_owned()));
    }
    let body = wire.body.unwrap_or_default();
    let mut file_name = decode_lossy_utf8(&body.file_name);
    let mut dedup_key = String::new();
    for raw in &body.dedup_containers {
        if let Ok(Some(k)) = read_dedup_container(raw) {
            dedup_key = k;
        }
    }
    if dedup_key.is_empty()
        && let Some(bytes) = body.sha1.and_then(|s| s.value)
    {
        dedup_key = sha1_bytes_to_dedup_key(&bytes);
    }
    if dedup_key.is_empty() {
        dedup_key.clone_from(&photo_id);
    }
    if file_name.is_empty() {
        file_name = format!("{photo_id}.bin");
    }

    Ok(MediaItem {
        photo_id,
        file_name,
        dedup_key,
    })
}

fn album_item_from_wire(wire: AlbumItemWire) -> Result<AlbumItem, RpcError> {
    let album_id = decode_lossy_utf8(&wire.album_id);
    if album_id.is_empty() {
        return Err(RpcError::Other("Error parsing album_id".to_owned()));
    }
    let body = wire.body.unwrap_or_default();
    let title = decode_lossy_utf8(&body.title);
    let cover_photo_id = body
        .cover
        .and_then(|c| c.value)
        .map(|bytes| decode_lossy_utf8(&bytes));
    Ok(AlbumItem {
        album_id,
        title,
        cover_photo_id,
    })
}

/// Decode a Google Photos library state or page response into a typed [`LibraryPage`].
pub fn decode_library_page(bytes: &[u8]) -> Result<LibraryPage, RpcError> {
    let resp = map_decode(LibraryPageRespWire::decode(bytes))?;
    let Some(root) = resp.root else {
        return Err(RpcError::WireDecode(
            "Library page response missing root message".to_owned(),
        ));
    };
    let mut page = LibraryPage {
        resume_token: decode_lossy_utf8(&root.resume_token),
        items: Vec::with_capacity(root.items.len()),
        albums: Vec::with_capacity(root.albums.len()),
    };
    for wire_item in root.items {
        match media_item_from_wire(wire_item) {
            Ok(item) => page.items.push(item),
            Err(err) => {
                log_warn(
                    "rpc.protocol",
                    Some("decode_media_item_skipped"),
                    &[("error", LogFieldValue::from(err.to_string()))],
                    &format!("Failed to parse media item: {err}"),
                );
            }
        }
    }
    for wire_album in root.albums {
        match album_item_from_wire(wire_album) {
            Ok(album) => page.albums.push(album),
            Err(err) => {
                log_warn(
                    "rpc.protocol",
                    Some("decode_album_item_skipped"),
                    &[("error", LogFieldValue::from(err.to_string()))],
                    &format!("Failed to parse album: {err}"),
                );
            }
        }
    }
    Ok(page)
}

/// Encode a `GET_LIBRARY_STATE` request fetching only section `3` (document/utility clusters).
pub fn encode_library_clusters_request() -> Result<Vec<u8>, RpcError> {
    let mut w = ProtoWriter::with_capacity(512);
    w.write_message(1, |m1| {
        m1.write_spec_node(3, &LIB_STATE_SECTION_3)?;
        m1.write_str(6, "")?;
        m1.write_spec_fields(LIB_STATE_AFTER_TOKEN)
    })?;
    w.write_spec_node(2, &LIB_OUTER_2)?;
    Ok(w.into_bytes())
}

/// Encode a utility-collection filter descriptor targeting a special category enum (`14` = Screenshots & recordings).
pub fn encode_special_category_filter(category_id: i64) -> Result<Vec<u8>, RpcError> {
    Ok(encode_search_query_proto(&SearchQuerySpec::Structured {
        predicates: vec![SearchPredicateSpec::FunctionalCategory {
            cluster_id: None,
            category: Some(category_id),
        }],
        label: None,
    }))
}

/// Encode a utility-collection filter descriptor targeting a Google Photos document cluster ID (`"AF1Qip..."`).
pub fn encode_cluster_filter(cluster_id: &str) -> Result<Vec<u8>, RpcError> {
    Ok(encode_search_query_proto(&SearchQuerySpec::Structured {
        predicates: vec![SearchPredicateSpec::FunctionalCategory {
            cluster_id: Some(cluster_id.to_owned()),
            category: None,
        }],
        label: None,
    }))
}

fn read_nested_bytes(
    mut buf: &[u8],
    target_field: u32,
    first_only: bool,
) -> Result<Vec<u8>, RpcError> {
    let ctx = DecodeContext::default();
    let mut out = Vec::new();
    while buf.has_remaining() {
        let (field, wire) = map_decode(decode_key(&mut buf))?;
        if field == target_field && wire == WireType::LengthDelimited {
            map_decode(proto_bytes::merge(wire, &mut out, &mut buf, ctx.clone()))?;
            if first_only {
                break;
            }
        } else {
            map_decode(skip_field(wire, field, &mut buf, ctx.clone()))?;
        }
    }
    Ok(out)
}

fn decode_cluster_entry(
    mut buf: &[u8],
) -> Result<Option<(String, DocumentCluster, bool)>, RpcError> {
    let ctx = DecodeContext::default();
    let mut cluster_id = String::new();
    let mut title = String::new();
    let mut filter_bytes = Vec::new();
    while buf.has_remaining() {
        let (field, wire) = map_decode(decode_key(&mut buf))?;
        match (field, wire) {
            (1, WireType::LengthDelimited) => {
                let mut inner = Vec::new();
                map_decode(proto_bytes::merge(wire, &mut inner, &mut buf, ctx.clone()))?;
                cluster_id = decode_lossy_utf8(&read_nested_bytes(&inner, 1, true)?);
            }
            (2, WireType::LengthDelimited) => {
                let mut inner = Vec::new();
                map_decode(proto_bytes::merge(wire, &mut inner, &mut buf, ctx.clone()))?;
                title = decode_lossy_utf8(&read_nested_bytes(&inner, 6, true)?);
            }
            (11, WireType::LengthDelimited) => {
                let mut inner = Vec::new();
                map_decode(proto_bytes::merge(wire, &mut inner, &mut buf, ctx.clone()))?;
                let bytes = read_nested_bytes(&inner, 1, false)?;
                if !bytes.is_empty() {
                    filter_bytes = bytes;
                }
            }
            _ => map_decode(skip_field(wire, field, &mut buf, ctx.clone()))?,
        }
    }
    let clean_title = title.trim();
    if clean_title.is_empty() {
        return Ok(None);
    }
    let has_explicit = !filter_bytes.is_empty();
    if !has_explicit && !cluster_id.is_empty() {
        filter_bytes = encode_cluster_filter(&cluster_id)?;
    }
    if filter_bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        clean_title.to_lowercase(),
        DocumentCluster {
            title: clean_title.to_owned(),
            filter_bytes,
        },
        has_explicit,
    )))
}

/// Decode `root.field 10` utility/document clusters from a `GET_LIBRARY_STATE` response into `lowercase_title -> DocumentCluster`.
pub fn decode_library_clusters(bytes: &[u8]) -> Result<HashMap<String, DocumentCluster>, RpcError> {
    let resp = map_decode(LibraryClustersRespWire::decode(bytes))?;
    let Some(root) = resp.root else {
        return Ok(HashMap::new());
    };
    let mut clusters = HashMap::new();
    let mut explicit_keys = HashSet::new();
    for raw_entry in &root.raw_entries {
        if let Some((key, cluster, has_explicit)) = decode_cluster_entry(raw_entry)? {
            if has_explicit {
                explicit_keys.insert(key.clone());
                clusters.insert(key, cluster);
            } else if !explicit_keys.contains(&key) {
                clusters.entry(key).or_insert(cluster);
            }
        }
    }
    Ok(clusters)
}
