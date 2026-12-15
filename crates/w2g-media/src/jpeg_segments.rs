//! JPEG marker constants and the marker-segment walker used by EXIF/XMP mutation and aspect ratio sniffing.

/// Every JPEG segment marker starts with this prefix byte.
pub const JPEG_MARKER_PREFIX: u8 = 0xFF;

/// Smallest legal length field of a JPEG segment (the two length bytes alone).
pub const JPEG_MIN_SEGMENT_LENGTH: usize = 2;

/// APP0 marker (JFIF).
pub const JPEG_APP0_MARKER: u8 = 0xE0;

/// APP1 marker (Exif and XMP).
pub const JPEG_APP1_MARKER: u8 = 0xE1;

/// APP15 marker (last `APPn` segment).
pub const JPEG_APP15_MARKER: u8 = 0xEF;

/// TEM standalone marker (carries no length field).
pub const JPEG_TEM_MARKER: u8 = 0x01;

/// RST0 standalone marker.
pub const JPEG_RST0_MARKER: u8 = 0xD0;

/// RST7 standalone marker.
pub const JPEG_RST7_MARKER: u8 = 0xD7;

/// EOI (End of Image) marker.
pub const JPEG_EOI_MARKER: u8 = 0xD9;

/// SOS (Start of Scan) marker.
pub const JPEG_SOS_MARKER: u8 = 0xDA;

/// Return `true` when `marker` is a standalone JPEG marker without a length field (TEM or RST0..RST7).
#[inline]
#[must_use]
pub fn is_standalone_marker(marker: u8) -> bool {
    marker == JPEG_TEM_MARKER || (JPEG_RST0_MARKER..=JPEG_RST7_MARKER).contains(&marker)
}

/// Return `true` when `marker` is a SOF marker carrying frame dimensions.
#[inline]
#[must_use]
pub fn is_sof_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
    )
}

/// A parsed JPEG marker segment descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JpegSegment {
    /// Byte offset of the leading `0xFF` marker prefix (including any `0xFF` fill bytes).
    pub marker_offset: usize,
    pub marker: u8,
    pub payload_offset: usize,
    pub payload_length: usize,
}

/// Iterator over JPEG marker segments before SOS/EOI.
#[derive(Debug)]
pub struct JpegSegments<'a> {
    data: &'a [u8],
    pos: usize,
    tolerant: bool,
    done: bool,
}

impl Iterator for JpegSegments<'_> {
    type Item = JpegSegment;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let size = self.data.len();
        while self.pos + 2 <= size {
            if self.data[self.pos] != JPEG_MARKER_PREFIX {
                if !self.tolerant {
                    self.done = true;
                    return None;
                }
                self.pos += 1;
                continue;
            }
            let marker_offset = self.pos;
            let mut marker = self.data[self.pos + 1];
            self.pos += 2;
            while marker == JPEG_MARKER_PREFIX && self.pos < size {
                marker = self.data[self.pos];
                self.pos += 1;
            }
            if marker == 0x00 || marker == JPEG_MARKER_PREFIX {
                if !self.tolerant {
                    self.done = true;
                    return None;
                }
                continue;
            }
            if is_standalone_marker(marker) {
                return Some(JpegSegment {
                    marker_offset,
                    marker,
                    payload_offset: self.pos,
                    payload_length: 0,
                });
            }
            if marker == JPEG_EOI_MARKER || marker == JPEG_SOS_MARKER {
                self.done = true;
                return None;
            }
            if self.pos + 2 > size {
                self.done = true;
                return None;
            }
            let length =
                u16::from_be_bytes([self.data[self.pos], self.data[self.pos + 1]]) as usize;
            if length < JPEG_MIN_SEGMENT_LENGTH {
                self.done = true;
                return None;
            }
            let payload_offset = self.pos + 2;
            let payload_length = length - 2;
            self.pos = payload_offset.saturating_add(payload_length);
            return Some(JpegSegment {
                marker_offset,
                marker,
                payload_offset,
                payload_length,
            });
        }
        self.done = true;
        None
    }
}

/// Walk JPEG marker segments starting at byte offset `start` (typically `2`, after SOI).
///
/// Skips `0xFF` fill bytes, yields standalone markers with `payload_length == 0`,
/// stops at SOS/EOI or invalid/truncated lengths, and yields declared lengths even
/// if the payload runs past EOF (callers enforce their own bounds checks).
#[must_use]
pub fn jpeg_segments(data: &[u8], start: usize, tolerant: bool) -> JpegSegments<'_> {
    JpegSegments {
        data,
        pos: start,
        tolerant,
        done: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_fill_bytes_before_a_marker() {
        let data = [
            JPEG_MARKER_PREFIX,
            JPEG_MARKER_PREFIX,
            JPEG_MARKER_PREFIX,
            JPEG_APP1_MARKER,
            0x00,
            0x04,
            0xAA,
            0xBB,
            JPEG_MARKER_PREFIX,
            JPEG_EOI_MARKER,
        ];
        let segs: Vec<JpegSegment> = jpeg_segments(&data, 0, false).collect();
        assert_eq!(
            segs,
            vec![JpegSegment {
                marker_offset: 0,
                marker: JPEG_APP1_MARKER,
                payload_offset: 6,
                payload_length: 2,
            }]
        );
    }

    #[test]
    fn handles_byte_stuffed_zero_and_trailing_fill_bytes() {
        let stuffed = [
            JPEG_MARKER_PREFIX,
            0x00,
            JPEG_MARKER_PREFIX,
            JPEG_APP1_MARKER,
            0x00,
            0x03,
            0x42,
        ];
        assert_eq!(jpeg_segments(&stuffed, 0, false).count(), 0);
        let tolerant_segs: Vec<JpegSegment> = jpeg_segments(&stuffed, 0, true).collect();
        assert_eq!(
            tolerant_segs,
            vec![JpegSegment {
                marker_offset: 2,
                marker: JPEG_APP1_MARKER,
                payload_offset: 6,
                payload_length: 1,
            }]
        );
        assert_eq!(
            jpeg_segments(&[JPEG_MARKER_PREFIX, JPEG_MARKER_PREFIX], 0, false).count(),
            0
        );
    }

    #[test]
    fn standalone_markers_yield_zero_payload_length() {
        let data = [
            JPEG_MARKER_PREFIX,
            JPEG_RST0_MARKER,
            JPEG_MARKER_PREFIX,
            JPEG_TEM_MARKER,
            JPEG_MARKER_PREFIX,
            JPEG_EOI_MARKER,
        ];
        let segs: Vec<JpegSegment> = jpeg_segments(&data, 0, false).collect();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].marker, JPEG_RST0_MARKER);
        assert_eq!(segs[0].payload_length, 0);
        assert_eq!(segs[1].marker, JPEG_TEM_MARKER);
        assert_eq!(segs[1].payload_length, 0);
    }

    #[test]
    fn strict_mode_stops_on_stray_bytes_while_tolerant_mode_skips_to_next_marker() {
        let data = [
            0x00,
            0x01,
            JPEG_MARKER_PREFIX,
            JPEG_APP0_MARKER,
            0x00,
            0x04,
            0xAA,
            0xBB,
        ];
        assert_eq!(jpeg_segments(&data, 0, false).count(), 0);

        let segs: Vec<JpegSegment> = jpeg_segments(&data, 0, true).collect();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].marker, JPEG_APP0_MARKER);
        assert_eq!(segs[0].payload_length, 2);
    }

    #[test]
    fn stops_cleanly_at_sos_eoi_and_truncated_lengths() {
        let before_sos = [
            JPEG_MARKER_PREFIX,
            JPEG_APP0_MARKER,
            0x00,
            0x04,
            0xAA,
            0xBB,
            JPEG_MARKER_PREFIX,
            JPEG_SOS_MARKER,
            0x00,
            0x02,
        ];
        assert_eq!(jpeg_segments(&before_sos, 0, false).count(), 1);

        let before_eoi = [
            JPEG_MARKER_PREFIX,
            JPEG_APP0_MARKER,
            0x00,
            0x04,
            0xAA,
            0xBB,
            JPEG_MARKER_PREFIX,
            JPEG_EOI_MARKER,
        ];
        assert_eq!(jpeg_segments(&before_eoi, 0, false).count(), 1);

        // Marker present but the two length bytes are truncated.
        assert_eq!(
            jpeg_segments(&[JPEG_MARKER_PREFIX, JPEG_APP0_MARKER, 0x00], 0, false).count(),
            0
        );
        // Declared length below the minimum legal segment length.
        assert_eq!(
            jpeg_segments(
                &[JPEG_MARKER_PREFIX, JPEG_APP0_MARKER, 0x00, 0x01],
                0,
                false
            )
            .count(),
            0
        );
    }
}
