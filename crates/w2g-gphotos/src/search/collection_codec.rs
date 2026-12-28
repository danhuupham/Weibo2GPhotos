use std::collections::HashSet;

use prost::Message;
use serde_json::Value;

use super::DEDUP_KEY_FIELD;
use crate::error::RpcError;
use crate::proto::{ProtoWriter, decode_lossy_utf8, map_decode};

#[derive(Clone, PartialEq, Message)]
struct ProtoSearchItemWire {
    #[prost(bytes = "vec", repeated, tag = "4")]
    dedup_keys: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoSearchPageWire {
    #[prost(message, repeated, tag = "1")]
    items: Vec<ProtoSearchItemWire>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    next_tokens: Vec<Vec<u8>>,
}

/// Encode a binary-Protobuf `PhotosSearchItems` request from a utility-collection filter descriptor and optional resume token.
pub fn encode_collection_search_request_from_filter(
    filter_bytes: &[u8],
    page_token: Option<&str>,
) -> Result<Vec<u8>, RpcError> {
    if filter_bytes.is_empty() {
        return Err(RpcError::Other(
            "Collection search filter descriptor cannot be empty".to_owned(),
        ));
    }
    // Preserve exact `[8, 3]` wire field order expected by Google Photos and integration tests.
    let mut writer = ProtoWriter::with_capacity(filter_bytes.len() + 32);
    writer.write_bytes(8, filter_bytes)?;
    if let Some(tok) = page_token.filter(|s| !s.is_empty()) {
        writer.write_str(3, tok)?;
    }
    Ok(writer.into_bytes())
}

/// Decode a binary-Protobuf `PhotosSearchItems` response page into `(dedup_keys, next_token)`.
///
/// Rejects non-empty wire pages whose rows contain no usable deduplication keys so
/// malformed or schema-drifted responses are not mistaken for a truly empty page.
pub fn decode_proto_search_page(body: &[u8]) -> Result<(Vec<String>, Option<String>), RpcError> {
    let page = map_decode(ProtoSearchPageWire::decode(body))?;
    let raw_items = page.items.len();
    let keys: Vec<String> = page
        .items
        .into_iter()
        .filter_map(|item| {
            item.dedup_keys
                .into_iter()
                .next()
                .map(|raw| decode_lossy_utf8(&raw))
                .filter(|dk| !dk.is_empty())
        })
        .collect();
    if raw_items > 0 && keys.is_empty() {
        return Err(RpcError::WireDecode(format!(
            "Collection search page returned {raw_items} item(s) without usable dedup keys"
        )));
    }
    let next_token = page
        .next_tokens
        .into_iter()
        .rev()
        .map(|raw| decode_lossy_utf8(&raw))
        .find(|tok| !tok.is_empty());
    Ok((keys, next_token))
}

/// Split a JSPB `PhotosSearchItems` or `PhotosGetUserTrash` response into `(items, next_token)`.
#[must_use]
pub fn decode_jspb_items_and_token(payload: &Value) -> (Vec<Value>, Option<String>) {
    let Some(arr) = payload.as_array() else {
        return (Vec::new(), None);
    };
    let items = arr
        .first()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let next_token = arr
        .get(1)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (items, next_token)
}

/// Extract unseen deduplication keys (`item[3]`) from JSPB search or trash result entries.
pub fn extract_jspb_dedup_keys(items: &[Value], seen: &mut HashSet<String>) -> Vec<String> {
    let mut keys = Vec::new();
    for item in items {
        let Some(arr) = item.as_array() else {
            continue;
        };
        let Some(dk) = arr
            .get(DEDUP_KEY_FIELD)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if seen.insert(dk.to_owned()) {
            keys.push(dk.to_owned());
        }
    }
    keys
}
