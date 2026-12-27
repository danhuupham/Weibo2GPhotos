use prost::Message;

use super::{
    COMMIT_FOOTER_BYTES, CommitItem, LossyStrField1, ScottyTicket, UPLOAD_TIMESTAMP_NANOS,
    UploadQuality, current_unix_secs, last_non_empty_lossy,
};
use crate::error::RpcError;
use crate::proto::map_decode;

#[derive(Clone, PartialEq, Message)]
pub(super) struct DeviceInfoWire {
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

pub(super) fn device_info_wire(
    model: &str,
    make: &str,
    android_api_version: i64,
) -> DeviceInfoWire {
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
