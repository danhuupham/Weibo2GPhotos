//! Read JPEG markers without decoding scans or discarding unknown segments.

use std::collections::HashMap;

use crate::{MuxError, XMP_NAMESPACE};

const SOI: &[u8] = b"\xff\xd8";
const EOI: u8 = 0xd9;
const SOS: u8 = 0xda;
const DNL: u8 = 0xdc;
const APP1: u8 = 0xe1;
const EXTENDED_XMP: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const CAMERA_NAMESPACE: &[u8] = b"http://ns.google.com/photos/1.0/camera/";

pub(super) fn has_motion_metadata(jpeg: &[u8]) -> bool {
    let Some(mut rest) = jpeg.strip_prefix(SOI) else {
        return false;
    };
    while let Some((kind, payload)) = next_segment(&mut rest, false) {
        if matches!(kind, SOS | EOI) {
            break;
        }
        if kind == APP1 && is_xmp(payload) && advertises_motion(payload) {
            return true;
        }
    }
    false
}

pub(super) fn insertion_offset(jpeg: &[u8]) -> Result<usize, MuxError> {
    let mut rest = jpeg.strip_prefix(SOI).ok_or(MuxError::InvalidJpeg)?;
    let mut insert_at = SOI.len();
    let mut leading_app = true;
    let mut in_scan = false;
    let mut saw_frame = false;
    let mut saw_scan = false;
    let mut saw_xmp = false;

    while let Some((kind, payload)) = next_segment(&mut rest, in_scan) {
        if kind == EOI && saw_scan {
            return finish_jpeg(rest, saw_xmp, insert_at);
        }
        if matches!(kind, 0xd8 | EOI) {
            break;
        }
        if kind == APP1 && is_xmp(payload) {
            if advertises_motion(payload) {
                return Err(MuxError::AlreadyMotionPhoto);
            }
            saw_xmp = true;
        }
        leading_app &= (0xe0..=0xef).contains(&kind);
        if leading_app {
            insert_at = jpeg.len() - rest.len();
        }
        if is_start_of_frame(kind) {
            if payload.len() < 6 {
                break;
            }
            saw_frame = true;
        }
        if kind == SOS {
            if !saw_frame || payload.len() < 4 {
                break;
            }
            saw_scan = true;
        }
        in_scan = kind == SOS || (kind == DNL && in_scan);
    }

    Err(MuxError::InvalidJpeg)
}

fn finish_jpeg(rest: &[u8], saw_xmp: bool, insert_at: usize) -> Result<usize, MuxError> {
    if saw_xmp {
        Err(MuxError::ExistingXmp)
    } else if !rest.is_empty() {
        Err(MuxError::JpegTrailingData)
    } else {
        Ok(insert_at)
    }
}

fn is_start_of_frame(kind: u8) -> bool {
    matches!(
        kind,
        0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf
    )
}

fn next_segment<'a>(rest: &mut &'a [u8], in_scan: bool) -> Option<(u8, &'a [u8])> {
    loop {
        let tail = if in_scan {
            rest.get(rest.iter().position(|&byte| byte == 0xff)?..)?
        } else {
            *rest
        };
        let prefix_len = tail.iter().take_while(|&&byte| byte == 0xff).count();
        if prefix_len == 0 {
            return None;
        }
        let (&kind, after_marker) = tail.get(prefix_len..)?.split_first()?;
        if in_scan && matches!(kind, 0 | 0xd0..=0xd7) {
            // A stuffed byte or restart marker stays inside scan data.
            *rest = after_marker;
            continue;
        }
        if kind == 0 || matches!(kind, 0xd0..=0xd7) {
            return None;
        }
        if matches!(kind, 0x01 | 0xd8 | EOI) {
            *rest = after_marker;
            return Some((kind, &[]));
        }
        let ([hi, lo], body) = after_marker.split_first_chunk::<2>()?;
        let size = usize::from(u16::from_be_bytes([*hi, *lo])).checked_sub(2)?;
        let (payload, next) = body.split_at_checked(size)?;
        *rest = next;
        return Some((kind, payload));
    }
}

fn is_xmp(payload: &[u8]) -> bool {
    payload.starts_with(XMP_NAMESPACE) || payload.starts_with(EXTENDED_XMP)
}

#[derive(Default)]
struct CameraFields {
    binding: Option<bool>,
    motion: Option<bool>,
    legacy: bool,
}

fn advertises_motion(xmp: &[u8]) -> bool {
    let mut fields = HashMap::<&[u8], CameraFields>::new();
    let parsed = visit_attributes(xmp, |name, value| {
        if let Some(prefix) = name.strip_prefix(b"xmlns:") {
            let field = fields.entry(prefix).or_default();
            // A different binding for the same prefix makes detection ambiguous.
            field.binding = Some(value == CAMERA_NAMESPACE && field.binding != Some(false));
        } else if let Some((prefix, property)) = qualified_name(name) {
            if !matches!(
                property,
                b"MotionPhoto" | b"MicroVideo" | b"MicroVideoOffset"
            ) {
                return;
            }
            let field = fields.entry(prefix).or_default();
            match property {
                b"MotionPhoto" => {
                    field.motion = Some(value == b"1" && field.motion != Some(false));
                }
                b"MicroVideo" => field.legacy |= value == b"1",
                b"MicroVideoOffset" => field.legacy |= positive_ascii_integer(value),
                _ => {}
            }
        }
    });
    if parsed.is_none() {
        return false;
    }
    let mut motion = None;
    let mut legacy = false;
    for field in fields.values().filter(|field| field.binding == Some(true)) {
        if let Some(active) = field.motion {
            // A modern flag takes precedence over legacy properties on any camera prefix.
            motion = Some(active && motion != Some(false));
        }
        legacy |= field.legacy;
    }
    motion.unwrap_or(legacy)
}

fn qualified_name(name: &[u8]) -> Option<(&[u8], &[u8])> {
    let colon = name.iter().position(|&byte| byte == b':')?;
    (colon > 0).then_some((&name[..colon], &name[colon + 1..]))
}

fn positive_ascii_integer(value: &[u8]) -> bool {
    !value.is_empty()
        && value.iter().all(u8::is_ascii_digit)
        && value.iter().any(|&byte| byte != b'0')
}

// This is a conservative reader for XMP's attribute spelling, not a general XML
// parser. Unsupported packages remain untouched via ExistingXmp.
fn visit_attributes<'a>(
    mut xml: &'a [u8],
    mut visit: impl FnMut(&'a [u8], &'a [u8]),
) -> Option<()> {
    while let Some(start) = xml.iter().position(|&byte| byte == b'<') {
        xml = &xml[start + 1..];
        let special: &[(&[u8], &[u8])] = &[
            (b"!--", b"-->"),
            (b"![CDATA[", b"]]>"),
            (b"?", b"?>"),
            (b"/", b">"),
        ];
        if let Some((prefix, suffix)) = special.iter().find(|(prefix, _)| xml.starts_with(prefix)) {
            let rest = &xml[prefix.len()..];
            let end = rest
                .windows(suffix.len())
                .position(|bytes| bytes == *suffix)?;
            xml = &rest[end + suffix.len()..];
            continue;
        }
        if xml.starts_with(b"!") {
            return None;
        }
        let name_end = xml
            .iter()
            .position(|&byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'))?;
        if name_end == 0 {
            return None;
        }
        xml = read_attributes(&xml[name_end..], &mut visit)?;
    }
    Some(())
}

fn read_attributes<'a>(
    mut xml: &'a [u8],
    visit: &mut impl FnMut(&'a [u8], &'a [u8]),
) -> Option<&'a [u8]> {
    loop {
        xml = xml.trim_ascii_start();
        if let Some(rest) = xml.strip_prefix(b">").or_else(|| xml.strip_prefix(b"/>")) {
            return Some(rest);
        }
        let name_end = xml
            .iter()
            .position(|&byte| byte.is_ascii_whitespace() || byte == b'=')?;
        if name_end == 0 {
            return None;
        }
        let (name, rest) = xml.split_at(name_end);
        let (&quote @ (b'\'' | b'"'), value) = rest
            .trim_ascii_start()
            .strip_prefix(b"=")?
            .trim_ascii_start()
            .split_first()?
        else {
            return None;
        };
        let end = value.iter().position(|&byte| byte == quote)?;
        visit(name, &value[..end]);
        xml = &value[end + 1..];
    }
}
