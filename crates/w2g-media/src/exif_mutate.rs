//! In-memory JPEG EXIF timestamp neutralization and fresh-upload byte mutation.

use image::metadata::Orientation;

use w2g_core::constants::{DISPLAY_EXIF_OFFSET, DISPLAY_EXIF_OFFSET_NUL};
use w2g_core::media_magic::{EXIF_MAGIC, JPEG_SOI, PNG_MAGIC};

use crate::decode::png_chunks;
use crate::jpeg_segments::{JPEG_APP0_MARKER, JPEG_APP1_MARKER, jpeg_segments};

const MIN_EXIF_DATE: &[u8] = b"0000:00:00 00:00:00\x00";
const MIN_EXIF_DATE_NO_NUL: &[u8] = b"0000:00:00 00:00:00";
const EXIF_DATE_LEN: usize = 19;
const EXIF_OFFSET_LEN: usize = 6;
const TIFF_OFFSET_LEN: usize = 7;

const _: () = assert!(DISPLAY_EXIF_OFFSET.len() == EXIF_OFFSET_LEN);
const _: () = assert!(DISPLAY_EXIF_OFFSET_NUL.len() == TIFF_OFFSET_LEN);

fn parse_two_ascii_digits(bytes: &[u8]) -> Option<u8> {
    if bytes.len() != 2 || !bytes[0].is_ascii_digit() || !bytes[1].is_ascii_digit() {
        return None;
    }
    Some((bytes[0] - b'0') * 10 + (bytes[1] - b'0'))
}

fn is_exif_date_bytes(slice: &[u8]) -> bool {
    if slice.len() != EXIF_DATE_LEN
        || !slice[0..4].iter().all(u8::is_ascii_digit)
        || slice[4] != b':'
        || slice[7] != b':'
        || slice[10] != b' '
        || slice[13] != b':'
        || slice[16] != b':'
    {
        return false;
    }
    let Some(month) = parse_two_ascii_digits(&slice[5..7]) else {
        return false;
    };
    let Some(day) = parse_two_ascii_digits(&slice[8..10]) else {
        return false;
    };
    let Some(hour) = parse_two_ascii_digits(&slice[11..13]) else {
        return false;
    };
    let Some(minute) = parse_two_ascii_digits(&slice[14..16]) else {
        return false;
    };
    let Some(second) = parse_two_ascii_digits(&slice[17..19]) else {
        return false;
    };
    month <= 12 && day <= 31 && hour <= 23 && minute <= 59 && second <= 59
}

fn is_exif_offset_bytes(slice: &[u8]) -> bool {
    if slice.len() != EXIF_OFFSET_LEN || !matches!(slice[0], b'+' | b'-') || slice[3] != b':' {
        return false;
    }
    let Some(hours) = parse_two_ascii_digits(&slice[1..3]) else {
        return false;
    };
    let Some(minutes) = parse_two_ascii_digits(&slice[4..6]) else {
        return false;
    };
    hours <= 14 && minutes <= 59
}

fn rewrite_exif_dates_and_offsets(app1_data: &[u8]) -> (Vec<u8>, usize) {
    let mut out = app1_data.to_vec();
    let mut pos = 0;
    while pos + EXIF_DATE_LEN <= out.len() {
        if is_exif_date_bytes(&out[pos..pos + EXIF_DATE_LEN]) {
            out[pos..pos + EXIF_DATE_LEN].copy_from_slice(MIN_EXIF_DATE_NO_NUL);
            pos += EXIF_DATE_LEN;
        } else {
            pos += 1;
        }
    }
    let mut offset_count = 0usize;
    let mut off_pos = 0;
    while off_pos + EXIF_OFFSET_LEN <= out.len() {
        if is_exif_offset_bytes(&out[off_pos..off_pos + EXIF_OFFSET_LEN]) {
            out[off_pos..off_pos + EXIF_OFFSET_LEN].copy_from_slice(DISPLAY_EXIF_OFFSET);
            offset_count += 1;
            off_pos += EXIF_OFFSET_LEN;
        } else {
            off_pos += 1;
        }
    }
    (out, offset_count)
}

const TIFF_ASCII: u16 = 2;
const TIFF_SHORT: u16 = 3;
const TIFF_LONG: u16 = 4;
const TIFF_MAGIC: u16 = 42;
const TIFF_HEADER_LEN: usize = 8;
const TIFF_ENTRY_LEN: usize = 12;
const TIFF_TAG_ORIENTATION: u16 = 0x0112;
const TIFF_TAG_EXIF_IFD_POINTER: u16 = 0x8769;
const TIFF_TAG_DATE_TIME_ORIGINAL: u16 = 0x9003;
const TIFF_TAG_OFFSET_TIME: u16 = 0x9010;
const TIFF_TAG_OFFSET_TIME_ORIGINAL: u16 = 0x9011;
const TIFF_TAG_OFFSET_TIME_DIGITIZED: u16 = 0x9012;
const MIN_ORIENTATION: u16 = 1;
const MAX_ORIENTATION: u16 = 8;

const JPEG_COMMENT_MARKER: &[u8] = b"\xff\xfe\x00\x05w2g";
const PNG_IEND_TYPE: &[u8] = b"IEND";
const PNG_CHUNK_WRAPPER_LEN: usize = 12;
const PNG_TEXT_TYPE: &[u8] = b"tEXt";
const PNG_TEXT_PAYLOAD: &[u8] = b"w2g\x001";

fn extract_exif_orientation(app1_payload: &[u8]) -> Option<u16> {
    let tiff = app1_payload.strip_prefix(EXIF_MAGIC)?;
    Orientation::from_exif_chunk(tiff).map(|orient| u16::from(orient.to_exif()))
}

fn build_min_exif_payload(orientation: Option<u16>) -> Vec<u8> {
    let valid_orientation =
        orientation.filter(|&o| (MIN_ORIENTATION..=MAX_ORIENTATION).contains(&o));
    let ifd0_count: u16 = if valid_orientation.is_some() { 3 } else { 2 };
    let ifd0_at = TIFF_HEADER_LEN;
    let exif_ifd_at = ifd0_at + 2 + (ifd0_count as usize) * TIFF_ENTRY_LEN + 4;
    let data_at = exif_ifd_at + 2 + 3 * TIFF_ENTRY_LEN + 4;
    let mut data: Vec<u8> = Vec::new();

    let mut add = |value: &[u8]| -> u32 {
        if !(data_at + data.len()).is_multiple_of(2) {
            data.push(0);
        }
        let offset = (data_at + data.len()) as u32;
        data.extend_from_slice(value);
        offset
    };

    let offset_time = add(DISPLAY_EXIF_OFFSET_NUL);
    let offset_original = add(DISPLAY_EXIF_OFFSET_NUL);
    let offset_digitized = add(DISPLAY_EXIF_OFFSET_NUL);
    let date_offset = add(MIN_EXIF_DATE);

    let push_entry = |buf: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&kind.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };

    let mut ifd0 = Vec::with_capacity(2 + (ifd0_count as usize) * TIFF_ENTRY_LEN + 4);
    ifd0.extend_from_slice(&ifd0_count.to_le_bytes());
    if let Some(orient) = valid_orientation {
        ifd0.extend_from_slice(&TIFF_TAG_ORIENTATION.to_le_bytes());
        ifd0.extend_from_slice(&TIFF_SHORT.to_le_bytes());
        ifd0.extend_from_slice(&1u32.to_le_bytes());
        ifd0.extend_from_slice(&orient.to_le_bytes());
        ifd0.extend_from_slice(&0u16.to_le_bytes());
    }
    push_entry(
        &mut ifd0,
        TIFF_TAG_EXIF_IFD_POINTER,
        TIFF_LONG,
        1,
        exif_ifd_at as u32,
    );
    push_entry(
        &mut ifd0,
        TIFF_TAG_OFFSET_TIME,
        TIFF_ASCII,
        TIFF_OFFSET_LEN as u32,
        offset_time,
    );
    ifd0.extend_from_slice(&0u32.to_le_bytes());

    let mut exif_ifd = Vec::with_capacity(2 + 3 * TIFF_ENTRY_LEN + 4);
    exif_ifd.extend_from_slice(&3u16.to_le_bytes());
    push_entry(
        &mut exif_ifd,
        TIFF_TAG_DATE_TIME_ORIGINAL,
        TIFF_ASCII,
        MIN_EXIF_DATE.len() as u32,
        date_offset,
    );
    push_entry(
        &mut exif_ifd,
        TIFF_TAG_OFFSET_TIME_ORIGINAL,
        TIFF_ASCII,
        TIFF_OFFSET_LEN as u32,
        offset_original,
    );
    push_entry(
        &mut exif_ifd,
        TIFF_TAG_OFFSET_TIME_DIGITIZED,
        TIFF_ASCII,
        TIFF_OFFSET_LEN as u32,
        offset_digitized,
    );
    exif_ifd.extend_from_slice(&0u32.to_le_bytes());

    let mut out = Vec::with_capacity(
        EXIF_MAGIC.len() + TIFF_HEADER_LEN + ifd0.len() + exif_ifd.len() + data.len(),
    );
    out.extend_from_slice(EXIF_MAGIC);
    out.extend_from_slice(b"II");
    out.extend_from_slice(&TIFF_MAGIC.to_le_bytes());
    out.extend_from_slice(&(ifd0_at as u32).to_le_bytes());
    out.extend_from_slice(&ifd0);
    out.extend_from_slice(&exif_ifd);
    out.extend_from_slice(&data);
    out
}

fn build_min_exif_app1(orientation: Option<u16>) -> Vec<u8> {
    let payload = build_min_exif_payload(orientation);
    let seg_len = (payload.len() + 2) as u16;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(b"\xff\xe1");
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

fn find_exif_app1(data: &[u8]) -> Option<(usize, usize)> {
    if !data.starts_with(JPEG_SOI) {
        return None;
    }
    for seg in jpeg_segments(data, 2, false) {
        if seg.payload_offset.checked_add(seg.payload_length)? > data.len() {
            return None;
        }
        if seg.marker == JPEG_APP1_MARKER
            && data[seg.payload_offset..seg.payload_offset + seg.payload_length]
                .starts_with(EXIF_MAGIC)
        {
            return Some((seg.payload_offset, seg.payload_length));
        }
    }
    None
}

pub(crate) fn jpeg_exif_orientation(data: &[u8]) -> Option<u16> {
    let (idx, len) = find_exif_app1(data)?;
    extract_exif_orientation(&data[idx..idx + len])
}

fn insert_after_app0(data: &[u8]) -> usize {
    let Some(first) = jpeg_segments(data, 2, false).next() else {
        return 2;
    };
    if first.marker != JPEG_APP0_MARKER {
        return 2;
    }
    first
        .payload_offset
        .checked_add(first.payload_length)
        .filter(|&end| end <= data.len())
        .unwrap_or(2)
}

/// Anchor a JPEG's display time to the upload timestamp in `+07:00`.
///
/// Rewrites existing EXIF dates to `0000:00:00 00:00:00` and every `OffsetTime*` to `+07:00`
/// in place when offsets already exist; otherwise replaces or inserts a minimal synthetic
/// Exif APP1 preserving any valid `Orientation` (`1..=8`) tag.
#[must_use]
pub fn pin_jpeg_exif_time(data: &[u8]) -> Vec<u8> {
    let Some((exif_idx, seg_len)) = find_exif_app1(data) else {
        if !data.starts_with(JPEG_SOI) {
            return data.to_vec();
        }
        let insert_at = insert_after_app0(data);
        let app1 = build_min_exif_app1(None);
        let mut out = Vec::with_capacity(data.len() + app1.len());
        out.extend_from_slice(&data[..insert_at]);
        out.extend_from_slice(&app1);
        out.extend_from_slice(&data[insert_at..]);
        return out;
    };

    let app1_data = &data[exif_idx..exif_idx + seg_len];
    let (new_app1, offset_count) = rewrite_exif_dates_and_offsets(app1_data);

    if offset_count == 0 {
        let orientation = extract_exif_orientation(app1_data);
        let replacement = build_min_exif_payload(orientation);
        let new_len = ((replacement.len() + 2) as u16).to_be_bytes();
        let mut out = Vec::with_capacity(data.len() - seg_len + replacement.len());
        out.extend_from_slice(&data[..exif_idx - 2]);
        out.extend_from_slice(&new_len);
        out.extend_from_slice(&replacement);
        out.extend_from_slice(&data[exif_idx + seg_len..]);
        return out;
    }

    if new_app1.as_slice() != app1_data && new_app1.len() == app1_data.len() {
        let mut out = Vec::with_capacity(data.len());
        out.extend_from_slice(&data[..exif_idx]);
        out.extend_from_slice(&new_app1);
        out.extend_from_slice(&data[exif_idx + seg_len..]);
        return out;
    }

    data.to_vec()
}

/// Insert a JPEG COM segment (`\xff\xfe\x00\x05w2g`) right after SOI for a fresh upload hash.
/// Returns `None` for non-JPEG input.
#[must_use]
pub fn mutate_jpeg_for_fresh_upload(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(JPEG_SOI) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() + JPEG_COMMENT_MARKER.len());
    out.extend_from_slice(&data[..2]);
    out.extend_from_slice(JPEG_COMMENT_MARKER);
    out.extend_from_slice(&data[2..]);
    Some(out)
}

fn mutate_png_for_fresh_upload(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(PNG_MAGIC) {
        return None;
    }
    for chunk in png_chunks(data) {
        if chunk.kind == PNG_IEND_TYPE {
            let pos = chunk.offset;
            let mut chunk_body = Vec::with_capacity(PNG_TEXT_TYPE.len() + PNG_TEXT_PAYLOAD.len());
            chunk_body.extend_from_slice(PNG_TEXT_TYPE);
            chunk_body.extend_from_slice(PNG_TEXT_PAYLOAD);
            let crc = crc32fast::hash(&chunk_body);

            let mut out =
                Vec::with_capacity(data.len() + PNG_CHUNK_WRAPPER_LEN + PNG_TEXT_PAYLOAD.len());
            out.extend_from_slice(&data[..pos]);
            out.extend_from_slice(&(PNG_TEXT_PAYLOAD.len() as u32).to_be_bytes());
            out.extend_from_slice(&chunk_body);
            out.extend_from_slice(&crc.to_be_bytes());
            out.extend_from_slice(&data[pos..]);
            return Some(out);
        }
    }
    None
}

/// Insert an inert metadata chunk/marker into JPEG or PNG bytes for a fresh upload.
#[must_use]
pub fn mutate_image_for_fresh_upload(data: &[u8]) -> Option<Vec<u8>> {
    if data.starts_with(JPEG_SOI) {
        mutate_jpeg_for_fresh_upload(data)
    } else if data.starts_with(PNG_MAGIC) {
        mutate_png_for_fresh_upload(data)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Clone, Copy)]
    enum TestEndian {
        Little,
        Big,
    }

    impl TestEndian {
        fn read_u16(self, bytes: &[u8]) -> u16 {
            match self {
                Self::Little => u16::from_le_bytes([bytes[0], bytes[1]]),
                Self::Big => u16::from_be_bytes([bytes[0], bytes[1]]),
            }
        }

        fn read_u32(self, bytes: &[u8]) -> u32 {
            match self {
                Self::Little => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                Self::Big => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            }
        }
    }

    fn parse_exif_tags(data: &[u8]) -> (BTreeMap<u16, Vec<u8>>, BTreeMap<u16, Vec<u8>>) {
        let idx = data.windows(6).position(|w| w == EXIF_MAGIC).unwrap();
        let tiff = &data[idx + 6..];
        let endian = if &tiff[..2] == b"II" {
            TestEndian::Little
        } else {
            TestEndian::Big
        };
        let entries = |at: usize| -> BTreeMap<u16, Vec<u8>> {
            let count = endian.read_u16(&tiff[at..at + 2]) as usize;
            let mut map = BTreeMap::new();
            for i in 0..count {
                let pos = at + 2 + i * 12;
                let tag = endian.read_u16(&tiff[pos..pos + 2]);
                let kind = endian.read_u16(&tiff[pos + 2..pos + 4]);
                let size = endian.read_u32(&tiff[pos + 4..pos + 8]) as usize;
                let raw = &tiff[pos + 8..pos + 12];
                if kind == TIFF_ASCII {
                    let ptr = endian.read_u32(raw) as usize;
                    map.insert(tag, tiff[ptr..ptr + size].to_vec());
                } else {
                    map.insert(tag, raw.to_vec());
                }
            }
            map
        };
        let ifd0_at = endian.read_u32(&tiff[4..8]) as usize;
        let ifd0 = entries(ifd0_at);
        let exif_at = endian.read_u32(&ifd0[&0x8769]) as usize;
        let exif = entries(exif_at);
        (ifd0, exif)
    }

    fn build_test_tiff_exif_app1(
        endian: TestEndian,
        date: Option<&[u8]>,
        orientation: Option<u16>,
    ) -> Vec<u8> {
        let bo = match endian {
            TestEndian::Little => b"II",
            TestEndian::Big => b"MM",
        };
        let write_u16 = |buf: &mut Vec<u8>, v: u16| match endian {
            TestEndian::Little => buf.extend_from_slice(&v.to_le_bytes()),
            TestEndian::Big => buf.extend_from_slice(&v.to_be_bytes()),
        };
        let write_u32 = |buf: &mut Vec<u8>, v: u32| match endian {
            TestEndian::Little => buf.extend_from_slice(&v.to_le_bytes()),
            TestEndian::Big => buf.extend_from_slice(&v.to_be_bytes()),
        };
        let has_exif_ifd = date.is_some();
        let ifd0_count = u16::from(orientation.is_some()) + u16::from(has_exif_ifd);
        let ifd0_at = 8usize;
        let exif_ifd_at = ifd0_at + 2 + (ifd0_count as usize) * 12 + 4;
        let data_at = exif_ifd_at + if has_exif_ifd { 2 + 12 + 4 } else { 0 };
        let mut ifd0_entries = Vec::new();
        let mut exif_entries = Vec::new();
        let mut value_bytes = Vec::new();

        if let Some(o) = orientation {
            write_u16(&mut ifd0_entries, 0x0112);
            write_u16(&mut ifd0_entries, 3);
            write_u32(&mut ifd0_entries, 1);
            write_u16(&mut ifd0_entries, o);
            write_u16(&mut ifd0_entries, 0);
        }
        if let Some(d) = date {
            let date_offset = (data_at + value_bytes.len()) as u32;
            value_bytes.extend_from_slice(d);
            write_u16(&mut ifd0_entries, 0x8769);
            write_u16(&mut ifd0_entries, 4);
            write_u32(&mut ifd0_entries, 1);
            write_u32(&mut ifd0_entries, exif_ifd_at as u32);

            write_u16(&mut exif_entries, 0x9003);
            write_u16(&mut exif_entries, 2);
            write_u32(&mut exif_entries, d.len() as u32);
            write_u32(&mut exif_entries, date_offset);
        }
        let mut tiff = Vec::new();
        tiff.extend_from_slice(bo);
        write_u16(&mut tiff, 42);
        write_u32(&mut tiff, ifd0_at as u32);
        write_u16(&mut tiff, ifd0_count);
        tiff.extend_from_slice(&ifd0_entries);
        write_u32(&mut tiff, 0);
        if has_exif_ifd {
            write_u16(&mut tiff, 1);
            tiff.extend_from_slice(&exif_entries);
            write_u32(&mut tiff, 0);
        }
        tiff.extend_from_slice(&value_bytes);
        let mut payload = Vec::from(EXIF_MAGIC);
        payload.extend_from_slice(&tiff);
        let mut app1 = Vec::from(&b"\xff\xe1"[..]);
        app1.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        app1.extend_from_slice(&payload);
        app1
    }

    #[test]
    fn test_pin_jpeg_exif_time_synthetic_and_orientation_preservation() {
        let minimal_jpg = b"\xff\xd8\xff\xd9";
        let pinned = pin_jpeg_exif_time(minimal_jpg);
        assert_ne!(pinned, minimal_jpg);
        let (ifd0, exif) = parse_exif_tags(&pinned);
        assert_eq!(ifd0[&0x9010], b"+07:00\x00");
        assert_eq!(exif[&0x9003], b"0000:00:00 00:00:00\x00");
        assert_eq!(exif[&0x9011], b"+07:00\x00");
        assert_eq!(exif[&0x9012], b"+07:00\x00");
        assert_eq!(pin_jpeg_exif_time(&pinned), pinned);

        for endian in [TestEndian::Little, TestEndian::Big] {
            for orient in [3u16, 6, 8] {
                let app1 = build_test_tiff_exif_app1(
                    endian,
                    Some(b"2026:02:03 04:05:06\x00"),
                    Some(orient),
                );
                let mut jpg = Vec::from(&b"\xff\xd8"[..]);
                jpg.extend_from_slice(&app1);
                jpg.extend_from_slice(b"\xff\xd9");
                let repinned = pin_jpeg_exif_time(&jpg);
                let (r_ifd0, r_exif) = parse_exif_tags(&repinned);
                assert_eq!(
                    u16::from_le_bytes([r_ifd0[&0x0112][0], r_ifd0[&0x0112][1]]),
                    orient
                );
                assert_eq!(r_exif[&0x9003], b"0000:00:00 00:00:00\x00");
                assert_eq!(r_ifd0[&0x9010], b"+07:00\x00");
                assert_eq!(pin_jpeg_exif_time(&repinned), repinned);
            }
        }
    }

    #[test]
    fn test_extract_exif_orientation_all_values_and_edge_cases() {
        for endian in [TestEndian::Little, TestEndian::Big] {
            for orient in 1u16..=8 {
                let app1 = build_test_tiff_exif_app1(endian, None, Some(orient));
                assert_eq!(extract_exif_orientation(&app1[4..]), Some(orient));
            }
            for invalid in [0u16, 9, 255] {
                let app1 = build_test_tiff_exif_app1(endian, None, Some(invalid));
                assert_eq!(extract_exif_orientation(&app1[4..]), None);
            }
            let absent = build_test_tiff_exif_app1(endian, Some(b"2026:02:03 04:05:06\x00"), None);
            assert_eq!(extract_exif_orientation(&absent[4..]), None);
        }

        // Missing Exif\0\0 header is rejected.
        assert_eq!(
            extract_exif_orientation(b"II\x2a\x00\x08\x00\x00\x00"),
            None
        );

        // Non-standard TIFF_LONG (4) orientation tag is rejected per EXIF spec (`TIFF_SHORT` = 3).
        let mut long_payload = Vec::from(EXIF_MAGIC);
        long_payload.extend_from_slice(b"II");
        long_payload.extend_from_slice(&42u16.to_le_bytes());
        long_payload.extend_from_slice(&8u32.to_le_bytes());
        long_payload.extend_from_slice(&1u16.to_le_bytes());
        long_payload.extend_from_slice(&TIFF_TAG_ORIENTATION.to_le_bytes());
        long_payload.extend_from_slice(&TIFF_LONG.to_le_bytes());
        long_payload.extend_from_slice(&1u32.to_le_bytes());
        long_payload.extend_from_slice(&6u32.to_le_bytes());
        long_payload.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(extract_exif_orientation(&long_payload), None);
    }

    #[test]
    fn test_pin_jpeg_exif_time_in_place_and_edge_cases() {
        let payload = b"Exif\x00\x00prefix_2026:01:01 12:00:00_mid_2020:05:05 05:05:05_suffix_-06:00_+02:00_+08:00";
        let mut raw = Vec::from(&b"\xff\xd8\xff\xe1"[..]);
        raw.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        raw.extend_from_slice(payload);
        raw.extend_from_slice(b"\xff\xd9");

        let pinned = pin_jpeg_exif_time(&raw);
        assert_eq!(pinned.len(), raw.len());
        assert_eq!(
            pinned
                .windows(19)
                .filter(|w| *w == b"0000:00:00 00:00:00")
                .count(),
            2
        );
        assert_eq!(pinned.windows(6).filter(|w| *w == b"+07:00").count(), 3);

        // Out-of-range MakerNote-like byte patterns must not be mistaken for EXIF dates/offsets.
        assert!(!is_exif_offset_bytes(b"+99:00"));
        assert!(!is_exif_offset_bytes(b"-08:75"));
        assert!(is_exif_offset_bytes(b"+14:00"));
        assert!(is_exif_offset_bytes(b"-12:00"));
        assert!(!is_exif_date_bytes(b"2026:99:01 12:00:00"));
        assert!(is_exif_date_bytes(b"0000:00:00 00:00:00"));

        assert_eq!(pin_jpeg_exif_time(b""), b"");
    }

    #[test]
    fn test_mutate_image_for_fresh_upload() {
        let img = image::RgbImage::from_fn(32, 32, |x, y| {
            image::Rgb([(x * 7) as u8, (y * 7) as u8, 128])
        });
        let mut jpg_buf = Vec::new();
        image::DynamicImage::ImageRgb8(img.clone())
            .write_to(
                &mut std::io::Cursor::new(&mut jpg_buf),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let mutated_jpg = mutate_image_for_fresh_upload(&jpg_buf).unwrap();
        assert!(mutated_jpg.starts_with(b"\xff\xd8\xff\xfe\x00\x05w2g"));
        assert!(image::load_from_memory(&mutated_jpg).is_ok());

        let mut png_buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_buf),
                image::ImageFormat::Png,
            )
            .unwrap();
        let mutated_png = mutate_image_for_fresh_upload(&png_buf).unwrap();
        assert_ne!(mutated_png, png_buf);
        assert!(image::load_from_memory(&mutated_png).is_ok());

        assert!(mutate_image_for_fresh_upload(b"GIF89a...").is_none());
        assert!(mutate_image_for_fresh_upload(b"\x89PNG\r\n\x1a\ntruncated").is_none());
    }
}
