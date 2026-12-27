//! Aspect ratio validation and header-only image dimension extraction.

use thiserror::Error;
use w2g_core::constants::DEFAULT_ASPECT_RATIOS;

use crate::media_magic::{GIF_MAGIC_HEADERS, JPEG_SOI, PNG_MAGIC, is_sof_marker, jpeg_segments};

/// Relative tolerance threshold for aspect ratio matching (3%).
pub const ASPECT_RATIO_TOLERANCE: f64 = 0.03;

const MIN_HEADER_BYTES: usize = 8;
const PNG_HEADER_BYTES: usize = 24;
const GIF_HEADER_BYTES: usize = 10;
const WEBP_HEADER_BYTES: usize = 30;
const VP8L_SIGNATURE: u8 = 0x2F;
const SQUARE_RATIO_EPSILON: f64 = 1e-4;

/// Error returned when parsing an aspect ratio specification string fails.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AspectRatioError {
    #[error("invalid aspect ratio number '{0}'")]
    InvalidNumber(String),
    #[error("aspect ratio must be positive, got '{0}'")]
    NonPositive(String),
}

/// Parse a single aspect ratio representation (e.g. `"16:9"`, `"4/3"`, `"3x2"`, `"1.5"`) into a ratio.
pub fn parse_aspect_ratio_item(raw: &str) -> Result<f64, AspectRatioError> {
    let s = raw.trim();
    if let Some((left, right)) = s
        .split_once(':')
        .or_else(|| s.split_once('/'))
        .or_else(|| s.split_once('x'))
    {
        let left_t = left.trim();
        let right_t = right.trim();
        let w_val: f64 = left_t
            .parse()
            .map_err(|err| AspectRatioError::InvalidNumber(format!("{left_t} ({err})")))?;
        let h_val: f64 = right_t
            .parse()
            .map_err(|err| AspectRatioError::InvalidNumber(format!("{right_t} ({err})")))?;
        if !w_val.is_finite() || !h_val.is_finite() || w_val <= 0.0 || h_val <= 0.0 {
            return Err(AspectRatioError::NonPositive(s.to_owned()));
        }
        return Ok(w_val / h_val);
    }

    let r: f64 = s
        .parse()
        .map_err(|err| AspectRatioError::InvalidNumber(format!("{s} ({err})")))?;
    if !r.is_finite() || r <= 0.0 {
        return Err(AspectRatioError::NonPositive(s.to_owned()));
    }
    Ok(r)
}

/// Rapidly extract image `(width, height)` from raw bytes without full decoding,
/// falling back to `image` crate dimension/image decoding if header markers fail.
#[must_use]
pub fn get_image_dimensions_from_bytes(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < MIN_HEADER_BYTES {
        return None;
    }

    // 1. PNG
    if data.starts_with(PNG_MAGIC) && data.len() >= PNG_HEADER_BYTES {
        let w = u32::from_be_bytes(*data.get(16..)?.first_chunk::<4>()?);
        let h = u32::from_be_bytes(*data.get(20..)?.first_chunk::<4>()?);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }

    // 2. JPEG
    if data.starts_with(JPEG_SOI) {
        let data_len = data.len();
        let mut start = 2usize;
        while start < data_len.saturating_sub(1) {
            let mut found_bad_sof = None;
            for seg in jpeg_segments(data, start, true) {
                if !is_sof_marker(seg.marker) {
                    continue;
                }
                if seg.payload_offset + 5 <= data_len {
                    let h = u32::from(u16::from_be_bytes([
                        data[seg.payload_offset + 1],
                        data[seg.payload_offset + 2],
                    ]));
                    let w = u32::from(u16::from_be_bytes([
                        data[seg.payload_offset + 3],
                        data[seg.payload_offset + 4],
                    ]));
                    if w > 0 && h > 0 {
                        let transposed =
                            matches!(crate::exif_mutate::jpeg_exif_orientation(data), Some(5..=8));
                        return Some(if transposed { (h, w) } else { (w, h) });
                    }
                }
                found_bad_sof = Some(seg.payload_offset.saturating_sub(2));
                break;
            }
            match found_bad_sof {
                Some(next_start) if next_start > start => start = next_start,
                Some(next_start) => {
                    start = next_start.saturating_add(1);
                }
                None => break,
            }
        }
    }

    // 3. GIF
    if GIF_MAGIC_HEADERS.iter().any(|hdr| data.starts_with(hdr)) && data.len() >= GIF_HEADER_BYTES {
        let w = u32::from(u16::from_le_bytes([data[6], data[7]]));
        let h = u32::from(u16::from_le_bytes([data[8], data[9]]));
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }

    // 4. WebP (VP8, VP8L, VP8X)
    if data.starts_with(b"RIFF") && data.len() >= WEBP_HEADER_BYTES && &data[8..12] == b"WEBP" {
        let vp8_chunk = &data[12..16];
        let mut w = 0u32;
        let mut h = 0u32;
        if vp8_chunk == b"VP8 " && &data[23..26] == b"\x9d\x01\x2a" {
            w = u32::from(u16::from_le_bytes([data[26], data[27]]) & 0x3FFF);
            h = u32::from(u16::from_le_bytes([data[28], data[29]]) & 0x3FFF);
        } else if vp8_chunk == b"VP8L" && data[20] == VP8L_SIGNATURE {
            let (b1, b2, b3, b4) = (
                u32::from(data[21]),
                u32::from(data[22]),
                u32::from(data[23]),
                u32::from(data[24]),
            );
            w = 1 + (((b2 & 0x3F) << 8) | b1);
            h = 1 + (((b4 & 0x0F) << 10) | (b3 << 2) | ((b2 & 0xC0) >> 6));
        } else if vp8_chunk == b"VP8X" {
            w = 1 + u32::from_le_bytes([data[24], data[25], data[26], 0]);
            h = 1 + u32::from_le_bytes([data[27], data[28], data[29], 0]);
        }
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }

    // 5. Fallback to orientation-aware header dimensions (without decoding pixels)
    crate::decode::decode_oriented_dimensions(data)
}

/// Evaluation outcome for `AspectRatioFilter::evaluate_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AspectRatioEvaluation {
    pub is_valid: bool,
    pub dimensions: Option<(u32, u32)>,
}

/// Filter images based on standard photographic aspect ratios within 3% tolerance.
#[derive(Debug, Clone)]
pub struct AspectRatioFilter {
    pub tolerance: f64,
    pub enabled: bool,
    pub auto_orient: bool,
    targets: Vec<f64>,
}

impl Default for AspectRatioFilter {
    fn default() -> Self {
        Self::new(None::<&[&str]>, true, true)
    }
}

impl AspectRatioFilter {
    /// Build a filter from allowed ratio specifications (`None` uses `DEFAULT_ASPECT_RATIOS`).
    #[must_use]
    pub fn new<S: AsRef<str>>(
        allowed_ratios: Option<&[S]>,
        enabled: bool,
        auto_orient: bool,
    ) -> Self {
        let targets = match allowed_ratios {
            Some(list) => compile_targets(list.iter().map(AsRef::as_ref), auto_orient),
            None => compile_targets(DEFAULT_ASPECT_RATIOS.iter().copied(), auto_orient),
        };
        Self {
            tolerance: ASPECT_RATIO_TOLERANCE,
            enabled,
            auto_orient,
            targets,
        }
    }

    /// Check whether `(w, h)` matches any allowed aspect ratio within tolerance.
    #[must_use]
    pub fn matches(&self, w: u32, h: u32) -> bool {
        if !self.enabled {
            return true;
        }
        if w == 0 || h == 0 {
            return false;
        }

        let actual_ratio = f64::from(w) / f64::from(h);
        self.targets.iter().any(|&target_r| {
            let diff = (actual_ratio - target_r).abs() / target_r;
            diff <= self.tolerance
        })
    }

    /// Evaluate raw image bytes. Returns `is_valid=true, dimensions=None`
    /// when dimensions cannot be determined so downstream decoding handles errors.
    #[must_use]
    pub fn evaluate_bytes(&self, data: &[u8]) -> AspectRatioEvaluation {
        if !self.enabled {
            return AspectRatioEvaluation {
                is_valid: true,
                dimensions: None,
            };
        }
        let Some(dims @ (w, h)) = get_image_dimensions_from_bytes(data) else {
            return AspectRatioEvaluation {
                is_valid: true,
                dimensions: None,
            };
        };
        AspectRatioEvaluation {
            is_valid: self.matches(w, h),
            dimensions: Some(dims),
        }
    }
}

fn compile_targets<'a>(specs: impl Iterator<Item = &'a str>, auto_orient: bool) -> Vec<f64> {
    let mut targets: Vec<f64> = Vec::new();
    for spec in specs {
        let Ok(r) = parse_aspect_ratio_item(spec) else {
            continue;
        };
        if !targets.contains(&r) {
            targets.push(r);
        }
        if auto_orient && (r - 1.0).abs() > SQUARE_RATIO_EPSILON {
            let inv_r = 1.0 / r;
            if !targets.contains(&inv_r) {
                targets.push(inv_r);
            }
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_aspect_ratio_item() {
        let r = parse_aspect_ratio_item("16:9").unwrap();
        assert!((r - 16.0 / 9.0).abs() < 1e-12);

        let r = parse_aspect_ratio_item("4/3").unwrap();
        assert!((r - 4.0 / 3.0).abs() < 1e-12);

        let r = parse_aspect_ratio_item("3x2").unwrap();
        assert!((r - 1.5).abs() < 1e-12);

        let r = parse_aspect_ratio_item("1.5").unwrap();
        assert!((r - 1.5).abs() < 1e-12);

        assert!(matches!(
            parse_aspect_ratio_item("invalid"),
            Err(AspectRatioError::InvalidNumber(_))
        ));
        assert!(matches!(
            parse_aspect_ratio_item("-1:2"),
            Err(AspectRatioError::NonPositive(_))
        ));
        assert!(matches!(
            parse_aspect_ratio_item("0:2"),
            Err(AspectRatioError::NonPositive(_))
        ));
    }

    #[test]
    fn test_default_filter_matches_and_rejects() {
        let filt = AspectRatioFilter::default();
        for (w, h) in [
            (1000, 1000),
            (6000, 4000),
            (4000, 6000),
            (4032, 3024),
            (3024, 4032),
            (1080, 1350),
            (1350, 1080),
            (3500, 2500),
            (2500, 3500),
            (1920, 1080),
            (1080, 1920),
        ] {
            assert!(filt.matches(w, h), "expected {w}x{h} to match");
        }
        for (w, h) in [(1080, 2400), (200, 600), (1000, 1200)] {
            assert!(!filt.matches(w, h), "expected {w}x{h} to be rejected");
        }
    }

    #[test]
    fn screen_encoded_photos_with_the_configured_ratio_policy() {
        // A portrait photo is valid for a landscape ratio only when rotation is allowed.
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(3, 4)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        for (enabled, auto_orient, is_valid, dimensions) in [
            (true, false, false, Some((3, 4))),
            (true, true, true, Some((3, 4))),
            (false, false, true, None),
        ] {
            let filter = AspectRatioFilter::new(Some(&["4:3"]), enabled, auto_orient);
            assert_eq!(
                filter.evaluate_bytes(encoded.get_ref()),
                AspectRatioEvaluation {
                    is_valid,
                    dimensions,
                }
            );
        }
    }

    #[test]
    fn test_tolerance_and_no_auto_orient() {
        let no_orient = AspectRatioFilter::new(Some(&["16:9"]), true, false);
        assert!(no_orient.matches(1920, 1080));
        assert!(!no_orient.matches(1080, 1920));

        let two_one = AspectRatioFilter::new(Some(&["2:1"]), true, false);
        assert!(two_one.matches(105, 51));
        assert!(!two_one.matches(106, 51));

        let disabled = AspectRatioFilter::new(Some::<&[&str]>(&[]), false, true);
        assert!(disabled.matches(1080, 2400));
    }

    #[test]
    fn test_header_dimensions_formats() {
        // GIF89a
        let mut gif = Vec::from(&b"GIF89a"[..]);
        gif.extend_from_slice(&640u16.to_le_bytes());
        gif.extend_from_slice(&480u16.to_le_bytes());
        assert_eq!(get_image_dimensions_from_bytes(&gif), Some((640, 480)));

        // WebP VP8
        let mut lossy_payload = vec![0u8, 0, 0, 0x9d, 0x01, 0x2a];
        lossy_payload.extend_from_slice(&640u16.to_le_bytes());
        lossy_payload.extend_from_slice(&480u16.to_le_bytes());
        let mut webp_lossy = Vec::from(&b"RIFF"[..]);
        webp_lossy.extend_from_slice(&((lossy_payload.len() + 12) as u32).to_le_bytes());
        webp_lossy.extend_from_slice(b"WEBP");
        webp_lossy.extend_from_slice(b"VP8 ");
        webp_lossy.extend_from_slice(&(lossy_payload.len() as u32).to_le_bytes());
        webp_lossy.extend_from_slice(&lossy_payload);
        assert_eq!(
            get_image_dimensions_from_bytes(&webp_lossy),
            Some((640, 480))
        );

        // WebP VP8L
        let lossless_payload = [0x2fu8, 0x7f, 0xc2, 0x77, 0x00];
        let mut webp_lossless = Vec::from(&b"RIFF"[..]);
        webp_lossless.extend_from_slice(&((lossless_payload.len() + 21) as u32).to_le_bytes());
        webp_lossless.extend_from_slice(b"WEBP");
        webp_lossless.extend_from_slice(b"VP8L");
        webp_lossless.extend_from_slice(&(lossless_payload.len() as u32).to_le_bytes());
        webp_lossless.extend_from_slice(&lossless_payload);
        webp_lossless.extend_from_slice(&[0u8; 12]);
        assert_eq!(
            get_image_dimensions_from_bytes(&webp_lossless),
            Some((640, 480))
        );

        // WebP VP8X
        let mut extended_payload = vec![0u8, 0, 0, 0];
        extended_payload.extend_from_slice(&639u32.to_le_bytes()[..3]);
        extended_payload.extend_from_slice(&479u32.to_le_bytes()[..3]);
        let mut webp_extended = Vec::from(&b"RIFF"[..]);
        webp_extended.extend_from_slice(&((extended_payload.len() + 12) as u32).to_le_bytes());
        webp_extended.extend_from_slice(b"WEBP");
        webp_extended.extend_from_slice(b"VP8X");
        webp_extended.extend_from_slice(&(extended_payload.len() as u32).to_le_bytes());
        webp_extended.extend_from_slice(&extended_payload);
        assert_eq!(
            get_image_dimensions_from_bytes(&webp_extended),
            Some((640, 480))
        );

        // JPEG with fill bytes, standalone markers, and zero-dim SOF rescan
        let mut jpg = Vec::from(
            &b"\xff\xd8\xff\x01\xff\xd7\xff\xff\xff\xc0\x00\x40\x08\x00\x00\x00\x00\x01"[..],
        );
        jpg.extend_from_slice(b"\xff\xc2\x00\x08\x08\x01\xe0\x02\x80\x01");
        assert_eq!(get_image_dimensions_from_bytes(&jpg), Some((640, 480)));

        // PNG zero width rejected
        let mut bad_png = Vec::from(PNG_MAGIC);
        bad_png.extend_from_slice(&[0u8; 8]);
        bad_png.extend_from_slice(&0u32.to_be_bytes());
        bad_png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(get_image_dimensions_from_bytes(&bad_png), None);
    }
}
