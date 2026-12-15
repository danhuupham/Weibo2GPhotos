//! Streaming binary Protobuf reader, writer, and static mask-tree encoder backed by `prost::encoding`.

use prost::DecodeError;
use prost::bytes::{Buf, BufMut};
use prost::encoding::{
    DecodeContext, MAX_TAG, MIN_TAG, WireType, decode_key, decode_varint, encode_key,
    encode_varint, fixed32, fixed64, int64, skip_field as prost_skip_field,
};

use crate::error::RpcError;

/// Maximum nested message depth allowed while decoding binary Protobuf payloads.
pub const MAX_DEPTH: usize = 64;

/// Convert a `prost` wire decode result into [`RpcError::WireDecode`].
pub(crate) fn map_decode<T>(result: Result<T, DecodeError>) -> Result<T, RpcError> {
    result.map_err(|err| RpcError::WireDecode(err.to_string()))
}

/// Convert raw Protobuf string bytes into an owned [`String`] using lossy UTF-8 for wire resilience.
pub(crate) fn decode_lossy_utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Binary Protobuf wire types supported by Google Photos RPC payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WireKind {
    Varint = 0,
    Fixed64 = 1,
    Bytes = 2,
    Fixed32 = 5,
}

impl WireKind {
    /// Convert a [`WireType`] into a Google Photos RPC [`WireKind`], rejecting deprecated group wire types.
    pub(crate) fn from_wire_type(wire: WireType) -> Result<Self, RpcError> {
        match wire {
            WireType::Varint => Ok(Self::Varint),
            WireType::SixtyFourBit => Ok(Self::Fixed64),
            WireType::LengthDelimited => Ok(Self::Bytes),
            WireType::ThirtyTwoBit => Ok(Self::Fixed32),
            WireType::StartGroup | WireType::EndGroup => Err(RpcError::WireDecode(format!(
                "Unsupported protobuf wire type: {}",
                wire as u8
            ))),
        }
    }

    /// Convert [`WireKind`] into `prost::encoding::WireType`.
    pub(crate) const fn to_wire_type(self) -> WireType {
        match self {
            Self::Varint => WireType::Varint,
            Self::Fixed64 => WireType::SixtyFourBit,
            Self::Bytes => WireType::LengthDelimited,
            Self::Fixed32 => WireType::ThirtyTwoBit,
        }
    }
}

/// Static const mask-tree node encoded directly in slice order without heap maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecNode {
    Empty,
    Int(i64),
    RepeatedInt(&'static [i64]),
    Str(&'static str),
    Msg(&'static [(u32, Self)]),
}

fn validate_tag(field_num: u32) -> Result<(), RpcError> {
    if (MIN_TAG..=MAX_TAG).contains(&field_num) {
        Ok(())
    } else {
        Err(RpcError::WireEncode(format!(
            "Invalid protobuf field number: {field_num}"
        )))
    }
}

/// Streaming binary Protobuf encoder writing into a contiguous byte buffer via `prost::encoding`.
#[derive(Debug, Default, Clone)]
pub struct ProtoWriter {
    buf: Vec<u8>,
}

impl ProtoWriter {
    /// Create an empty [`ProtoWriter`].
    #[must_use]
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Create a [`ProtoWriter`] with pre-allocated capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    /// Consume the writer and return the encoded bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// View the encoded bytes written so far.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    /// Return the current encoded byte length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Return `true` when no bytes have been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Write a `(field_num, wire)` tag, rejecting out-of-range field numbers (including `0`).
    pub fn write_tag(&mut self, field_num: u32, wire: WireKind) -> Result<(), RpcError> {
        validate_tag(field_num)?;
        encode_key(field_num, wire.to_wire_type(), &mut self.buf);
        Ok(())
    }

    /// Write a signed 64-bit integer as a two's-complement varint field.
    pub fn write_int(&mut self, field_num: u32, value: i64) -> Result<(), RpcError> {
        validate_tag(field_num)?;
        int64::encode(field_num, &value, &mut self.buf);
        Ok(())
    }

    /// Write a length-delimited byte slice field.
    pub fn write_bytes(&mut self, field_num: u32, bytes: &[u8]) -> Result<(), RpcError> {
        self.write_tag(field_num, WireKind::Bytes)?;
        encode_varint(bytes.len() as u64, &mut self.buf);
        self.buf.put_slice(bytes);
        Ok(())
    }

    /// Write a length-delimited UTF-8 string field.
    pub fn write_str(&mut self, field_num: u32, value: &str) -> Result<(), RpcError> {
        self.write_bytes(field_num, value.as_bytes())
    }

    /// Write an empty length-delimited submessage (`len = 0`).
    pub fn write_empty_message(&mut self, field_num: u32) -> Result<(), RpcError> {
        self.write_bytes(field_num, &[])
    }

    /// Write a nested length-delimited submessage built by `build`.
    pub fn write_message(
        &mut self,
        field_num: u32,
        build: impl FnOnce(&mut Self) -> Result<(), RpcError>,
    ) -> Result<(), RpcError> {
        let mut sub = Self::new();
        build(&mut sub)?;
        self.write_bytes(field_num, sub.as_slice())
    }

    /// Encode a slice of `(field_num, SpecNode)` pairs in exact slice order.
    pub fn write_spec_fields(&mut self, fields: &[(u32, SpecNode)]) -> Result<(), RpcError> {
        for (field_num, node) in fields {
            self.write_spec_node(*field_num, node)?;
        }
        Ok(())
    }

    /// Encode a single [`SpecNode`] under `field_num`.
    pub fn write_spec_node(&mut self, field_num: u32, node: &SpecNode) -> Result<(), RpcError> {
        match node {
            SpecNode::Empty => self.write_empty_message(field_num),
            SpecNode::Int(v) => self.write_int(field_num, *v),
            SpecNode::RepeatedInt(vals) => {
                validate_tag(field_num)?;
                int64::encode_repeated(field_num, vals, &mut self.buf);
                Ok(())
            }
            SpecNode::Str(s) => self.write_str(field_num, s),
            SpecNode::Msg(fields) => self.write_message(field_num, |w| w.write_spec_fields(fields)),
        }
    }
}

/// Streaming cursor decoder over a borrowed binary Protobuf slice backed by `prost::encoding`.
#[derive(Debug, Clone)]
pub struct ProtoReader<'a> {
    buf: &'a [u8],
    depth: usize,
}

impl<'a> ProtoReader<'a> {
    /// Construct a cursor at the start of `buf` (depth `0`).
    #[must_use]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, depth: 0 }
    }

    /// Return `true` when all bytes have been consumed.
    #[must_use]
    pub const fn is_eof(&self) -> bool {
        self.buf.is_empty()
    }

    /// Return the number of unread bytes remaining.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.buf.remaining()
    }

    /// Decode a LEB128 varint with 10-byte / 64-bit overflow enforcement.
    pub fn read_varint(&mut self) -> Result<u64, RpcError> {
        map_decode(decode_varint(&mut self.buf))
    }

    /// Read the next `(field_num, WireKind)` tag, or `None` at EOF.
    pub fn read_tag(&mut self) -> Result<Option<(u32, WireKind)>, RpcError> {
        if !self.buf.has_remaining() {
            return Ok(None);
        }
        let (field_num, wire_type) = map_decode(decode_key(&mut self.buf))?;
        let wire = WireKind::from_wire_type(wire_type)?;
        Ok(Some((field_num, wire)))
    }

    /// Read a signed 64-bit integer encoded as a varint.
    pub fn read_i64(&mut self) -> Result<i64, RpcError> {
        Ok(self.read_varint()?.cast_signed())
    }

    /// Read a little-endian 64-bit fixed-width value.
    pub fn read_fixed64(&mut self) -> Result<u64, RpcError> {
        let mut value = 0_u64;
        map_decode(fixed64::merge(
            WireType::SixtyFourBit,
            &mut value,
            &mut self.buf,
            DecodeContext::default(),
        ))?;
        Ok(value)
    }

    /// Read a little-endian 32-bit fixed-width value.
    pub fn read_fixed32(&mut self) -> Result<u32, RpcError> {
        let mut value = 0_u32;
        map_decode(fixed32::merge(
            WireType::ThirtyTwoBit,
            &mut value,
            &mut self.buf,
            DecodeContext::default(),
        ))?;
        Ok(value)
    }

    /// Read a length-delimited byte slice without copying.
    pub fn read_bytes(&mut self) -> Result<&'a [u8], RpcError> {
        let len_u64 = self.read_varint()?;
        let len = usize::try_from(len_u64)
            .map_err(|err| RpcError::WireDecode(format!("Protobuf length exceeds usize: {err}")))?;
        if len > self.buf.len() {
            return Err(RpcError::WireDecode(
                "Truncated protobuf length-delimited field".to_owned(),
            ));
        }
        let (slice, rest) = self.buf.split_at(len);
        self.buf = rest;
        Ok(slice)
    }

    /// Read a length-delimited UTF-8 string (lossy UTF-8 conversion for resilience).
    pub fn read_str(&mut self) -> Result<String, RpcError> {
        Ok(decode_lossy_utf8(self.read_bytes()?))
    }

    /// Enter a length-delimited nested message, enforcing [`MAX_DEPTH`].
    pub fn read_nested(&mut self) -> Result<Self, RpcError> {
        if self.depth >= MAX_DEPTH {
            return Err(RpcError::WireDecode(
                "Protobuf nesting depth exceeded limit".to_owned(),
            ));
        }
        let slice = self.read_bytes()?;
        Ok(Self {
            buf: slice,
            depth: self.depth + 1,
        })
    }

    /// Skip an unrecognized field of `wire`.
    pub fn skip_field(&mut self, wire: WireKind) -> Result<(), RpcError> {
        map_decode(prost_skip_field(
            wire.to_wire_type(),
            MIN_TAG,
            &mut self.buf,
            DecodeContext::default(),
        ))
    }
}
