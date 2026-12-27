use prost::bytes::{Buf, BufMut};
use prost::encoding::{
    DecodeContext, WireType, bytes as proto_bytes, decode_key, message as proto_message, skip_field,
};
use prost::{DecodeError, Message};

use super::{
    BytesField1, EmptyField1, Int64Field1, LossyStrField1, MediaItem, StrField2,
    last_non_empty_lossy,
};
use crate::dedup::sha1_bytes_to_dedup_key;
use crate::error::RpcError;
use crate::proto::{WireKind, decode_lossy_utf8, map_decode};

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
pub(super) struct MediaItemWire {
    #[prost(bytes = "vec", tag = "1")]
    photo_id: Vec<u8>,
    #[prost(message, optional, tag = "2")]
    body: Option<MediaItemBodyWire>,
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

pub(super) fn media_item_from_wire(wire: MediaItemWire) -> Result<MediaItem, RpcError> {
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
