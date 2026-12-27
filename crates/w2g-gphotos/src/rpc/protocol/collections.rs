use std::collections::{HashMap, HashSet};

use prost::bytes::{Buf, BufMut};
use prost::encoding::{DecodeContext, WireType, bytes as proto_bytes, decode_key, skip_field};
use prost::{DecodeError, Message};
use w2g_core::logging::{LogFieldValue, log_warn};

use super::media::{MediaItemWire, media_item_from_wire};
use super::upload::{DeviceInfoWire, device_info_wire};
use super::{
    AlbumItem, BytesField1, DocumentCluster, Int64Field1, LibraryPage, LossyStrField1, StrField1,
    last_non_empty_lossy,
};
use crate::error::RpcError;
use crate::proto::{ProtoWriter, decode_lossy_utf8, map_decode};
use crate::rpc::library_masks::{
    LIB_OUTER_2, LIB_PAGE_AFTER_TOKEN, LIB_PAGE_BEFORE_TOKEN, LIB_STATE_AFTER_TOKEN,
    LIB_STATE_BEFORE_TOKEN, LIB_STATE_SECTION_3,
};
use crate::rpc::search_proto::{SearchPredicateSpec, SearchQuerySpec, encode_search_query_proto};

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
