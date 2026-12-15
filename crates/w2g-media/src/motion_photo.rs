//! Google Motion Photo XMP muxing for JPEG stills with companion MP4/MOV clips.

use std::borrow::Cow;

use w2g_core::media_magic::{
    ATOM_FREE, ATOM_FTYP, ATOM_MDAT, ATOM_MOOV, ATOM_SKIP, ATOM_WIDE, JPEG_SOI,
};

use crate::jpeg_segments::{JPEG_APP0_MARKER, JPEG_APP1_MARKER, JPEG_APP15_MARKER, jpeg_segments};

const XMP_NAMESPACE: &[u8] = b"http://ns.adobe.com/xap/1.0/\x00";
const XMP_EXT_NAMESPACE: &[u8] = b"http://ns.adobe.com/xmp/extension/\x00";
const MAX_APP1_PAYLOAD: usize = 0xFFFF - 2;
const HEADER_SCAN_BYTES: usize = 65_536;
const MIN_ATOM_HEADER_BYTES: usize = 12;
const MIN_ATOM_NAME_BYTES: usize = 8;

fn has_motion_marker(buf: &[u8]) -> bool {
    contains_subslice(buf, b"GCamera:MotionPhoto=")
        || contains_subslice(buf, b"GCamera:MicroVideoOffset=")
}

/// Return `true` if the JPEG already carries Google Motion Photo or `MicroVideo` XMP metadata.
#[must_use]
pub fn is_motion_photo(jpg_bytes: &[u8]) -> bool {
    let header = &jpg_bytes[..jpg_bytes.len().min(HEADER_SCAN_BYTES)];
    if has_motion_marker(header) {
        return true;
    }
    if !jpg_bytes.starts_with(JPEG_SOI) {
        return false;
    }
    for seg in jpeg_segments(jpg_bytes, 2, false) {
        let Some(seg_end) = seg.payload_offset.checked_add(seg.payload_length) else {
            break;
        };
        if seg_end > jpg_bytes.len() {
            break;
        }
        if seg.marker == JPEG_APP1_MARKER
            && seg_end > HEADER_SCAN_BYTES
            && has_motion_marker(&jpg_bytes[seg.payload_offset..seg_end])
        {
            return true;
        }
    }
    false
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Detect the container MIME type (`"video/quicktime"` or `"video/mp4"`) of an ISO-BMFF/QuickTime stream.
#[must_use]
pub fn detect_video_mime(video_bytes: &[u8]) -> &'static str {
    if video_bytes.len() >= MIN_ATOM_HEADER_BYTES && &video_bytes[4..8] == ATOM_FTYP {
        return if &video_bytes[8..12] == b"qt  " {
            "video/quicktime"
        } else {
            "video/mp4"
        };
    }
    if video_bytes.len() >= MIN_ATOM_NAME_BYTES {
        let atom = &video_bytes[4..8];
        if [
            ATOM_MDAT.as_slice(),
            ATOM_WIDE,
            ATOM_MOOV,
            ATOM_FREE,
            ATOM_SKIP,
        ]
        .contains(&atom)
        {
            return "video/quicktime";
        }
    }
    "video/mp4"
}

fn build_xmp(motion_length: usize, video_mime: &str) -> Vec<u8> {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 5.1.0-jc003">
  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
    <rdf:Description rdf:about=""
        xmlns:GCamera="http://ns.google.com/photos/1.0/camera/"
        xmlns:Container="http://ns.google.com/photos/1.0/container/"
        xmlns:Item="http://ns.google.com/photos/1.0/container/item/"
      GCamera:MotionPhoto="1"
      GCamera:MotionPhotoVersion="1"
      GCamera:MotionPhotoPresentationTimestampUs="-1">
      <Container:Directory>
        <rdf:Seq>
          <rdf:li rdf:parseType="Resource">
            <Container:Item
              Item:Mime="image/jpeg"
              Item:Semantic="Primary"
              Item:Length="0"
              Item:Padding="0"/>
          </rdf:li>
          <rdf:li rdf:parseType="Resource">
            <Container:Item
              Item:Mime="{video_mime}"
              Item:Semantic="MotionPhoto"
              Item:Length="{motion_length}"
              Item:Padding="0"/>
          </rdf:li>
        </rdf:Seq>
      </Container:Directory>
    </rdf:Description>
  </rdf:RDF>
</x:xmpmeta>
"#
    )
    .into_bytes()
}

fn strip_xmp_app1_segments(jpg_bytes: &[u8]) -> Cow<'_, [u8]> {
    if !jpg_bytes.starts_with(JPEG_SOI) {
        return Cow::Borrowed(jpg_bytes);
    }
    let mut skip_ranges: Vec<(usize, usize)> = Vec::new();
    for seg in jpeg_segments(jpg_bytes, 2, true) {
        if seg.marker != JPEG_APP1_MARKER || seg.payload_offset < 4 {
            continue;
        }
        let Some(seg_end) = seg.payload_offset.checked_add(seg.payload_length) else {
            break;
        };
        if seg_end > jpg_bytes.len() {
            break;
        }
        let payload = &jpg_bytes[seg.payload_offset..seg_end];
        if payload.starts_with(XMP_NAMESPACE) || payload.starts_with(XMP_EXT_NAMESPACE) {
            skip_ranges.push((seg.marker_offset, seg_end));
        }
    }
    if skip_ranges.is_empty() {
        return Cow::Borrowed(jpg_bytes);
    }
    let mut cleaned = Vec::with_capacity(jpg_bytes.len());
    let mut cursor = 0usize;
    for (start, end) in skip_ranges {
        if start > cursor {
            cleaned.extend_from_slice(&jpg_bytes[cursor..start]);
        }
        cursor = end;
    }
    if cursor < jpg_bytes.len() {
        cleaned.extend_from_slice(&jpg_bytes[cursor..]);
    }
    Cow::Owned(cleaned)
}

fn xmp_insert_offset(jpg_bytes: &[u8]) -> usize {
    let mut insert_at = 2usize;
    for seg in jpeg_segments(jpg_bytes, 2, false) {
        if !(JPEG_APP0_MARKER..=JPEG_APP15_MARKER).contains(&seg.marker) {
            break;
        }
        let Some(seg_end) = seg.payload_offset.checked_add(seg.payload_length) else {
            break;
        };
        if seg_end > jpg_bytes.len() {
            break;
        }
        insert_at = seg_end;
    }
    insert_at
}

/// Embed an MP4/MOV stream into a JPEG as a Google Motion Photo.
///
/// Non-JPEG input, empty video bytes, already-muxed input, or oversized XMP payloads
/// return `jpg_bytes` unchanged.
#[must_use]
pub fn embed_motion_photo(jpg_bytes: &[u8], video_bytes: &[u8]) -> Vec<u8> {
    embed_motion_photo_with_limit(jpg_bytes, video_bytes, MAX_APP1_PAYLOAD)
}

fn embed_motion_photo_with_limit(
    jpg_bytes: &[u8],
    video_bytes: &[u8],
    max_app1_payload: usize,
) -> Vec<u8> {
    if !jpg_bytes.starts_with(JPEG_SOI) || video_bytes.is_empty() || is_motion_photo(jpg_bytes) {
        return jpg_bytes.to_vec();
    }

    let xmp_body = build_xmp(video_bytes.len(), detect_video_mime(video_bytes));
    let payload_len = XMP_NAMESPACE.len() + xmp_body.len();
    if payload_len + 2 > max_app1_payload {
        return jpg_bytes.to_vec();
    }

    // Replace any pre-existing non-MotionPhoto XMP segments so Google Photos reads our GCamera container.
    let cleaned = strip_xmp_app1_segments(jpg_bytes);
    let seg_len = ((payload_len + 2) as u16).to_be_bytes();
    let insert_at = xmp_insert_offset(&cleaned);

    let mut out = Vec::with_capacity(cleaned.len() + 4 + payload_len + video_bytes.len());
    out.extend_from_slice(&cleaned[..insert_at]);
    out.extend_from_slice(b"\xff\xe1");
    out.extend_from_slice(&seg_len);
    out.extend_from_slice(XMP_NAMESPACE);
    out.extend_from_slice(&xmp_body);
    out.extend_from_slice(&cleaned[insert_at..]);
    out.extend_from_slice(video_bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_jpeg() -> Vec<u8> {
        let app0 = b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00";
        let len = (app0.len() + 2) as u16;
        let mut v = Vec::from(&b"\xff\xd8\xff\xe0"[..]);
        v.extend_from_slice(&len.to_be_bytes());
        v.extend_from_slice(app0);
        v.extend_from_slice(b"\xff\xd9");
        v
    }

    #[test]
    fn test_detect_video_mime_and_embed() {
        let mut mp4 = Vec::from(&b"\x00\x00\x00\x18ftypmp42"[..]);
        mp4.resize(4108, 0);
        assert_eq!(detect_video_mime(&mp4), "video/mp4");
        assert_eq!(
            detect_video_mime(b"\x00\x00\x00\x18ftypqt  \x00\x00"),
            "video/quicktime"
        );
        assert_eq!(
            detect_video_mime(b"\x00\x00\x00\x08wide\x00\x00"),
            "video/quicktime"
        );
        assert_eq!(
            detect_video_mime(b"\x00\x00\x00\x08mdat\x00\x00"),
            "video/quicktime"
        );
        assert_eq!(
            detect_video_mime(b"\x00\x00\x00\x08free\x00\x00"),
            "video/quicktime"
        );
        assert_eq!(
            detect_video_mime(b"\x00\x00\x00\x08skip\x00\x00"),
            "video/quicktime"
        );
        assert_eq!(detect_video_mime(b""), "video/mp4");

        let jpg = dummy_jpeg();
        assert!(!is_motion_photo(&jpg));
        let muxed = embed_motion_photo(&jpg, &mp4);
        assert!(is_motion_photo(&muxed));
        assert!(muxed.ends_with(&mp4));
        let xmp = String::from_utf8_lossy(&muxed[..muxed.len() - mp4.len()]);
        assert!(xmp.contains(r#"GCamera:MotionPhoto="1""#));
        assert!(xmp.contains(r#"GCamera:MotionPhotoPresentationTimestampUs="-1""#));
        assert!(xmp.contains(&format!(r#"Item:Length="{}""#, mp4.len())));
        assert!(xmp.contains(r#"Item:Mime="video/mp4""#));

        // Idempotent
        assert_eq!(embed_motion_photo(&muxed, &mp4), muxed);
        // Oversized XMP rejected
        assert_eq!(embed_motion_photo_with_limit(&jpg, &mp4, 32), jpg);
    }

    #[test]
    fn test_large_leading_app_segments_stay_idempotent() {
        let mut large_icc = Vec::from(&b"ICC_PROFILE\x00\x01\x01"[..]);
        large_icc.resize(large_icc.len() + 40_000, 0);
        let seg_len = ((large_icc.len() + 2) as u16).to_be_bytes();
        let mut app2 = Vec::with_capacity(4 + large_icc.len());
        app2.extend_from_slice(b"\xff\xe2");
        app2.extend_from_slice(&seg_len);
        app2.extend_from_slice(&large_icc);

        let mut jpg = Vec::from(&b"\xff\xd8"[..]);
        jpg.extend_from_slice(&app2);
        jpg.extend_from_slice(&app2);
        jpg.extend_from_slice(b"\xff\xd9");

        let mut mp4 = Vec::from(&b"\x00\x00\x00\x18ftypmp42"[..]);
        mp4.resize(4108, 0);
        let muxed_once = embed_motion_photo(&jpg, &mp4);
        assert!(is_motion_photo(&muxed_once));
        assert_eq!(embed_motion_photo(&muxed_once, &mp4), muxed_once);
    }

    #[test]
    fn test_legacy_microvideo_and_non_jpeg() {
        let payload = br#"http://ns.adobe.com/xap/1.0/\x00<GCamera:MicroVideoOffset="8"/>"#;
        let mut jpg = Vec::from(&b"\xff\xd8\xff\xe1"[..]);
        jpg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        jpg.extend_from_slice(payload);
        jpg.extend_from_slice(b"\xff\xd9");
        assert!(is_motion_photo(&jpg));
        assert_eq!(embed_motion_photo(&jpg, b"\x00\x00\x00\x18ftypmp42"), jpg);
        assert_eq!(
            embed_motion_photo(b"PNG123", b"\x00\x00\x00\x18ftypmp42"),
            b"PNG123"
        );
    }

    #[test]
    fn test_strip_xmp_removes_preceding_ff_fill_bytes() {
        let old_xmp = b"http://ns.adobe.com/xap/1.0/\x00<x:xmpmeta/>";
        let mut jpg = Vec::from(&b"\xff\xd8\xff\xff\xff\xe1"[..]);
        jpg.extend_from_slice(&((old_xmp.len() + 2) as u16).to_be_bytes());
        jpg.extend_from_slice(old_xmp);
        jpg.extend_from_slice(b"\xff\xd9");

        let cleaned = strip_xmp_app1_segments(&jpg);
        assert_eq!(cleaned.as_ref(), b"\xff\xd8\xff\xd9");
    }
}
