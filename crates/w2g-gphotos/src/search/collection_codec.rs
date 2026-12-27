use base64::Engine;
use std::collections::HashSet;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use percent_encoding::percent_decode_str;
use prost::Message;
use serde_json::Value;
use url::Url;

use super::DEDUP_KEY_FIELD;
use crate::error::RpcError;
use crate::proto::{ProtoReader, ProtoWriter, WireKind, decode_lossy_utf8, map_decode};

const MIN_COLLECTION_PROTO_LEN: usize = 3;
const NEXT_PROTO_TAGS: [u8; 3] = [0x12, 0x18, 0x22];
pub const MAX_COLLECTION_TITLE_LEN: usize = 80;

#[derive(Clone, PartialEq, Message)]
struct CollectionUrlTokenWire {
    #[prost(bytes = "vec", repeated, tag = "4")]
    filters: Vec<Vec<u8>>,
}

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

pub(super) fn percent_decode_collection_token(raw_tok: &str) -> String {
    percent_decode_str(raw_tok).decode_utf8_lossy().into_owned()
}

pub(super) fn decode_collection_proto_bytes(url_str: &str) -> Result<Vec<u8>, RpcError> {
    let parsed = Url::parse(url_str)
        .map_err(|err| RpcError::Other(format!("Invalid collection URL {url_str:?}: {err}")))?;
    let Some((_, tail)) = parsed.path().split_once("/documents/") else {
        return Err(RpcError::Other(format!(
            "Collection URL is missing '/documents/': {url_str}"
        )));
    };
    let raw_tok = tail.split('/').next().unwrap_or("");
    let token = percent_decode_collection_token(raw_tok);
    let unpadded = token.trim_end_matches('=');
    if unpadded.is_empty() {
        return Err(RpcError::Other(format!(
            "Collection URL has an empty '/documents/' token: {url_str}"
        )));
    }
    URL_SAFE_NO_PAD
        .decode(unpadded.as_bytes())
        .map_err(|err| RpcError::Other(format!("Invalid base64url in collection URL: {err}")))
}

/// Extract the human-readable title embedded in a `/documents/...` utility collection URL, if present.
#[must_use]
pub fn collection_title_from_url(url_str: &str) -> Option<String> {
    let raw = decode_collection_proto_bytes(url_str).ok()?;
    if raw.len() < MIN_COLLECTION_PROTO_LEN {
        return None;
    }
    let mut reader = ProtoReader::new(&raw);
    let start = reader.remaining();
    let (field, wire) = reader.read_tag().ok()??;
    if field != 1 || wire != WireKind::Bytes {
        return None;
    }
    let title_bytes = reader.read_bytes().ok()?;
    // Canonical encoding only: single-byte tag + single-byte length.
    if start - reader.remaining() != 2 + title_bytes.len()
        || title_bytes.is_empty()
        || title_bytes.len() > MAX_COLLECTION_TITLE_LEN
    {
        return None;
    }
    let end = raw.len() - reader.remaining();
    if end < raw.len() && !NEXT_PROTO_TAGS.contains(&raw[end]) {
        return None;
    }
    let title = std::str::from_utf8(title_bytes).ok()?;
    if !title.chars().all(|c| !c.is_control()) {
        return None;
    }
    Some(title.to_owned())
}

/// Return the unquoted audit label for a `/documents/...` URL or plain collection name.
#[must_use]
pub fn collection_label_from_url(url_str: &str) -> String {
    collection_title_from_url(url_str).unwrap_or_else(|| url_str.trim().to_owned())
}

/// Return a quoted human-readable hint (`'<title>'`) for a `/documents/...` URL or plain collection name.
#[must_use]
pub fn collection_url_hint(url_str: &str) -> String {
    let label = collection_label_from_url(url_str);
    if label.is_empty() {
        url_str.to_owned()
    } else {
        format!("'{label}'")
    }
}

/// Extract the `field 4` filter descriptor bytes from a `/documents/...` URL token.
pub fn extract_collection_filter_from_url(url_str: &str) -> Result<Vec<u8>, RpcError> {
    let raw = decode_collection_proto_bytes(url_str)?;
    let parsed = map_decode(CollectionUrlTokenWire::decode(raw.as_slice()))?;
    parsed
        .filters
        .into_iter()
        .rev()
        .find(|bytes| !bytes.is_empty())
        .ok_or_else(|| {
            RpcError::Other(format!(
                "Collection URL is missing filter descriptor: {url_str}"
            ))
        })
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
