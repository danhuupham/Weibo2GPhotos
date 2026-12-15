//! Orientation-aware image decoding and square JPEG cover thumbnail generation.

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageReader};
use thiserror::Error;

use w2g_core::media_magic::{JPEG_SOI, PNG_MAGIC};

use crate::jpeg_segments::{
    JPEG_EOI_MARKER, JPEG_MARKER_PREFIX, JPEG_MIN_SEGMENT_LENGTH, JPEG_SOS_MARKER, is_sof_marker,
    is_standalone_marker,
};

/// Default JPEG quality used for square cover candidate thumbnails.
pub const DEFAULT_COVER_JPEG_QUALITY: u8 = 92;

/// Maximum per-dimension and total pixel/alloc budgets for full image decodes.
/// Long-strip Weibo images (e.g. 800x37616) exceed 30,000px on one side while staying
/// far under the pixel budget, so the side caps follow the JPEG u16 dimension maximum;
/// the pixel/alloc budgets below remain the actual bomb guards.
const MAX_IMAGE_WIDTH: u32 = 65_535;
const MAX_IMAGE_HEIGHT: u32 = 65_535;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

fn within_pixel_budget(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_WIDTH);
    limits.max_image_height = Some(MAX_IMAGE_HEIGHT);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

/// Errors raised while decoding or encoding images.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImageCodecError {
    #[error("invalid or unsupported image payload")]
    DecodeFailed,
    #[error("target image dimension must be greater than zero")]
    InvalidDimension,
    #[error("image encoding failed: {0}")]
    EncodeFailed(String),
}

fn decode_oriented_image(data: &[u8]) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    reader.limits(decode_limits());
    let mut decoder = reader.into_decoder().ok()?;
    // image 0.25 has no max_image_pixels limit, so enforce the pixel budget ourselves
    // before the decoder allocates the full output buffer.
    let (decoded_w, decoded_h) = decoder.dimensions();
    if !within_pixel_budget(decoded_w, decoded_h) {
        return None;
    }
    let orient = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orient);
    let (w, h) = img.dimensions();
    (w > 0 && h > 0).then_some(img)
}

/// Read orientation-normalized `(width, height)` from image headers without decoding pixels.
#[must_use]
pub(crate) fn decode_oriented_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    reader.limits(decode_limits());
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || !within_pixel_budget(w, h) {
        return None;
    }
    let orient = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let swapped = matches!(
        orient,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    Some(if swapped { (h, w) } else { (w, h) })
}

/// Decode encoded image bytes into an orientation-normalized RGB8 buffer and `(width, height)`.
#[must_use]
pub fn decode_rgb8(data: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let img = decode_oriented_image(data)?;
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    (w > 0 && h > 0).then(|| (rgb.into_raw(), w, h))
}

/// Return `true` when `data` decodes to a valid non-empty image.
#[must_use]
pub fn is_decodable_image(data: &[u8]) -> bool {
    decode_oriented_image(data).is_some()
}

fn is_valid_jpeg_structure(data: &[u8]) -> bool {
    if data.len() < 4 || !data.starts_with(JPEG_SOI) {
        return false;
    }
    let mut pos = 2usize;
    let mut saw_sof = false;
    while pos + 2 <= data.len() {
        if data[pos] != JPEG_MARKER_PREFIX {
            return false;
        }
        pos += 1;
        while pos < data.len() && data[pos] == JPEG_MARKER_PREFIX {
            pos += 1;
        }
        if pos >= data.len() {
            return false;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0x00 {
            return false;
        }
        if is_standalone_marker(marker) {
            continue;
        }
        if marker == JPEG_EOI_MARKER || pos + 2 > data.len() {
            return false;
        }
        let length = usize::from(u16::from_be_bytes([data[pos], data[pos + 1]]));
        let Some(end) = pos.checked_add(length) else {
            return false;
        };
        if length < JPEG_MIN_SEGMENT_LENGTH || end > data.len() {
            return false;
        }
        if marker == JPEG_SOS_MARKER {
            return saw_sof
                && data[end..]
                    .windows(2)
                    .any(|w| w == [JPEG_MARKER_PREFIX, JPEG_EOI_MARKER]);
        }
        if is_sof_marker(marker) {
            if length < 7 {
                return false;
            }
            let h = u16::from_be_bytes([data[pos + 3], data[pos + 4]]);
            let w = u16::from_be_bytes([data[pos + 5], data[pos + 6]]);
            if w > 0 && h > 0 {
                saw_sof = true;
            }
        }
        pos = end;
    }
    false
}

/// One PNG chunk located by [`png_chunks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PngChunk<'a> {
    /// Byte offset of the chunk length field.
    pub offset: usize,
    /// Four-byte chunk type (e.g. `IHDR`, `IEND`).
    pub kind: &'a [u8],
    /// Chunk payload bytes (excluding length/type/CRC).
    pub payload: &'a [u8],
}

/// Iterate PNG chunks after the 8-byte signature, stopping at the first
/// truncated, overflowing, or out-of-bounds chunk.
pub(crate) fn png_chunks(data: &[u8]) -> impl Iterator<Item = PngChunk<'_>> {
    let mut pos = PNG_MAGIC.len();
    std::iter::from_fn(move || {
        if pos + 12 > data.len() {
            return None;
        }
        let chunk_len = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        let total = chunk_len.checked_add(12)?;
        let end = pos.checked_add(total)?;
        if end > data.len() {
            return None;
        }
        let chunk = PngChunk {
            offset: pos,
            kind: &data[pos + 4..pos + 8],
            payload: &data[pos + 8..pos + 8 + chunk_len],
        };
        pos = end;
        Some(chunk)
    })
}

fn is_valid_png_structure(data: &[u8]) -> bool {
    if data.len() < 33 || !data.starts_with(PNG_MAGIC) {
        return false;
    }
    let mut saw_ihdr = false;
    let mut saw_idat = false;
    for chunk in png_chunks(data) {
        if !saw_ihdr {
            if chunk.kind != b"IHDR" || chunk.payload.len() != 13 {
                return false;
            }
            let p = chunk.payload;
            let w = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
            let h = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
            if w == 0 || h == 0 {
                return false;
            }
            saw_ihdr = true;
        } else if chunk.kind == b"IDAT" {
            saw_idat = true;
        } else if chunk.kind == b"IEND" {
            return chunk.payload.is_empty() && saw_idat;
        }
    }
    false
}

fn is_valid_webp_structure(data: &[u8]) -> bool {
    if data.len() < 12 || !data.starts_with(b"RIFF") || &data[8..12] != b"WEBP" {
        return false;
    }
    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    riff_size >= 4
        && riff_size
            .checked_add(8)
            .is_some_and(|needed| data.len() >= needed)
        && crate::aspect_ratio::get_image_dimensions_from_bytes(data).is_some()
}

/// Perform fast structural header/container validation without full pixel decoding.
///
/// Validates SOF + SOS + post-SOS EOI (`FF D9`) for JPEGs (allowing Motion Photo MP4 trailers
/// after EOI without being fooled by EXIF thumbnail `FF D9`), IHDR/IDAT/IEND chunks for PNGs,
/// and complete RIFF container bounds for `WebP`. Unknown formats return `false` so callers
/// fall back to full pixel decoding.
#[must_use]
pub fn is_structurally_valid_image(data: &[u8]) -> bool {
    if data.starts_with(JPEG_SOI) {
        is_valid_jpeg_structure(data)
    } else if data.starts_with(PNG_MAGIC) {
        is_valid_png_structure(data)
    } else if data.starts_with(b"RIFF") {
        is_valid_webp_structure(data)
    } else {
        false
    }
}

/// Decode `data`, center-crop to a square, resize to `size x size`, and encode as JPEG.
///
/// Orientation metadata is applied before cropping so portrait photos keep upright framing.
/// `quality` is clamped to `1..=100`.
///
/// # Errors
/// Returns [`ImageCodecError::InvalidDimension`] when `size == 0`,
/// [`ImageCodecError::DecodeFailed`] when `data` is not a valid image, or
/// [`ImageCodecError::EncodeFailed`] when JPEG encoding fails.
pub fn render_square_jpeg_cover(
    data: &[u8],
    size: u32,
    quality: u8,
) -> Result<Vec<u8>, ImageCodecError> {
    if size == 0 {
        return Err(ImageCodecError::InvalidDimension);
    }
    let img = decode_oriented_image(data).ok_or(ImageCodecError::DecodeFailed)?;
    let (width, height) = img.dimensions();
    let crop_edge = width.min(height);
    if crop_edge == 0 {
        return Err(ImageCodecError::DecodeFailed);
    }
    let left = (width - crop_edge) / 2;
    let top = (height - crop_edge) / 2;
    let cropped = img.crop_imm(left, top, crop_edge, crop_edge);
    let resized = cropped.resize_exact(size, size, FilterType::Triangle);
    let rgb = resized.to_rgb8();

    let mut buf = Cursor::new(Vec::new());
    let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality.clamp(1, 100));
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|err| ImageCodecError::EncodeFailed(err.to_string()))?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgb, RgbImage};
    use w2g_core::media_magic::JPEG_MAGIC;

    fn encode_png(img: RgbImage) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .expect("encode png");
        out
    }

    fn encode_jpeg(img: RgbImage) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)
            .expect("encode jpeg");
        out
    }

    fn encode_webp(img: RgbImage) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
            .expect("encode webp");
        out
    }

    #[test]
    fn decode_rgb8_and_is_decodable_image_handle_valid_and_invalid_bytes() {
        let img = RgbImage::from_fn(24, 16, |_, _| Rgb([10, 20, 30]));
        let png = encode_png(img);
        assert!(is_decodable_image(&png));
        let (rgb, w, h) = decode_rgb8(&png).expect("decode valid png");
        assert_eq!((w, h), (24, 16));
        assert_eq!(rgb.len(), 24 * 16 * 3);
        assert_eq!(&rgb[..3], &[10, 20, 30]);

        assert!(!is_decodable_image(b"not an image"));
        assert!(decode_rgb8(b"not an image").is_none());
    }

    #[test]
    fn decoding_budget_accepts_real_photo_sizes_and_rejects_pixel_bombs() {
        // A real ~41 MP Sina photo (8192x5120) must still decode.
        assert!(within_pixel_budget(8192, 5120));
        assert!(within_pixel_budget(10_000, 10_000)); // exactly 100 MP
        // Over the budget but still below the per-dimension cap.
        assert!(!within_pixel_budget(10_001, 10_000));
        assert!(!within_pixel_budget(25_000, 25_000));
        assert_eq!(MAX_IMAGE_WIDTH, 65_535);
        assert_eq!(MAX_IMAGE_HEIGHT, 65_535);
        assert_eq!(MAX_DECODE_ALLOC_BYTES, 256 * 1024 * 1024);
    }

    #[test]
    fn decode_accepts_long_strip_images_over_the_old_side_cap() {
        // Real long strips in state.sqlite3 are 800x36492/800x37616: over the former
        // 30,000px side cap but far under the pixel budget, so they must decode.
        let tall = encode_jpeg(RgbImage::from_pixel(8, 31_000, Rgb([9, 8, 7])));
        assert!(is_decodable_image(&tall));
        let (_, w, h) = decode_rgb8(&tall).expect("decode tall strip");
        assert_eq!((w, h), (8, 31_000));
    }

    #[test]
    fn decode_rejects_huge_declared_dimensions_without_allocating() {
        let mut png = encode_png(RgbImage::from_pixel(4, 4, Rgb([1, 2, 3])));
        // PNG magic(8) + chunk length(4) + IHDR(4) + width(4) + height(4).
        png[16..20].copy_from_slice(&40_000u32.to_be_bytes());
        png[20..24].copy_from_slice(&40_000u32.to_be_bytes());
        assert!(decode_rgb8(&png).is_none());
        assert!(!is_decodable_image(&png));
    }

    #[test]
    fn decode_rejects_pixel_bomb_below_dimension_cap() {
        let mut jpg = encode_jpeg(RgbImage::from_pixel(4, 4, Rgb([9, 8, 7])));
        let sof = jpg
            .windows(2)
            .position(|w| w == [0xFF, 0xC0])
            .expect("SOF0 marker in encoded jpeg");
        // SOF0: marker(2) + length(2) + precision(1) + height(2) + width(2).
        jpg[sof + 5..sof + 7].copy_from_slice(&25_000u16.to_be_bytes());
        jpg[sof + 7..sof + 9].copy_from_slice(&25_000u16.to_be_bytes());
        // Under the dimension cap, so rejection must come from the pixel budget.
        let mut reader = ImageReader::new(Cursor::new(&jpg))
            .with_guessed_format()
            .expect("jpeg format guess");
        reader.limits(decode_limits());
        let decoder = reader.into_decoder().expect("crafted jpeg header decodes");
        assert_eq!(decoder.dimensions(), (25_000, 25_000));
        assert!(decode_rgb8(&jpg).is_none());
        assert!(!is_decodable_image(&jpg));
    }

    #[test]
    fn render_square_jpeg_cover_center_crops_landscape_and_portrait() {
        // Landscape 300x100: left/right bars blue, center 100x100 square red.
        let landscape = RgbImage::from_fn(300, 100, |x, _| {
            if (100..200).contains(&x) {
                Rgb([220, 20, 20])
            } else {
                Rgb([20, 20, 220])
            }
        });
        let jpg = render_square_jpeg_cover(&encode_png(landscape), 180, DEFAULT_COVER_JPEG_QUALITY)
            .expect("render landscape square cover");
        assert!(jpg.starts_with(JPEG_MAGIC));
        let (rgb, w, h) = decode_rgb8(&jpg).expect("decode rendered jpeg");
        assert_eq!((w, h), (180, 180));
        // Center pixel of the center-cropped square must stay strongly red.
        let mid = (90 * 180 + 90) * 3;
        assert!(
            rgb[mid] > 180 && rgb[mid + 2] < 60,
            "mid rgb={:?}",
            &rgb[mid..mid + 3]
        );

        // Portrait 100x300: top/bottom bars blue, center 100x100 square green.
        let portrait = RgbImage::from_fn(100, 300, |_, y| {
            if (100..200).contains(&y) {
                Rgb([20, 210, 20])
            } else {
                Rgb([20, 20, 220])
            }
        });
        let jpg_p = render_square_jpeg_cover(&encode_png(portrait), 64, 85)
            .expect("render portrait square cover");
        let (rgb_p, pw, ph) = decode_rgb8(&jpg_p).expect("decode portrait jpeg");
        assert_eq!((pw, ph), (64, 64));
        let mid_p = (32 * 64 + 32) * 3;
        assert!(
            rgb_p[mid_p + 1] > 170 && rgb_p[mid_p + 2] < 60,
            "mid portrait rgb={:?}",
            &rgb_p[mid_p..mid_p + 3]
        );
    }

    #[test]
    fn render_square_jpeg_cover_rejects_zero_size_and_corrupt_input() {
        let png = encode_png(RgbImage::from_pixel(16, 16, Rgb([1, 2, 3])));
        assert_eq!(
            render_square_jpeg_cover(&png, 0, DEFAULT_COVER_JPEG_QUALITY),
            Err(ImageCodecError::InvalidDimension)
        );
        assert_eq!(
            render_square_jpeg_cover(b"corrupt", 180, DEFAULT_COVER_JPEG_QUALITY),
            Err(ImageCodecError::DecodeFailed)
        );
    }

    #[test]
    fn structural_validation_handles_valid_motion_truncated_exif_and_corrupt_images() {
        let pattern = RgbImage::from_fn(64, 48, |x, y| {
            Rgb([((x * 7) % 256) as u8, ((y * 11) % 256) as u8, 120])
        });
        let valid_jpg = encode_jpeg(pattern.clone());
        let valid_png = encode_png(pattern.clone());
        let valid_webp = encode_webp(pattern);

        assert!(is_structurally_valid_image(&valid_jpg));
        assert!(is_structurally_valid_image(&valid_png));
        assert!(is_structurally_valid_image(&valid_webp));
        assert!(!is_structurally_valid_image(b"not-a-jpeg"));

        // Truncated JPEG missing post-SOS EOI must fail.
        let truncated_jpg = valid_jpg[..valid_jpg.len() - 2].to_vec();
        assert!(!is_structurally_valid_image(&truncated_jpg));

        // Motion Photo JPEG with MP4 trailer after valid EOI must pass.
        let mut motion_jpg = valid_jpg.clone();
        motion_jpg.extend_from_slice(b"\x00\x00\x00\x14ftypisom\x00\x00\x02\x00");
        assert!(is_structurally_valid_image(&motion_jpg));

        // JPEG with an APP1 EXIF segment containing an embedded thumbnail FF D9, but truncated
        // main scan (missing main EOI after SOS), must still fail structural validation.
        let mut exif_payload = b"Exif\x00\x00thumb\xff\xd8\x00\xff\xd9".to_vec();
        let app1_len = (exif_payload.len() + 2) as u16;
        let mut with_exif_truncated = Vec::new();
        with_exif_truncated.extend_from_slice(&valid_jpg[..2]);
        with_exif_truncated.extend_from_slice(&[0xFF, 0xE1]);
        with_exif_truncated.extend_from_slice(&app1_len.to_be_bytes());
        with_exif_truncated.append(&mut exif_payload);
        with_exif_truncated.extend_from_slice(&valid_jpg[2..valid_jpg.len() - 2]);
        assert!(!is_structurally_valid_image(&with_exif_truncated));

        // Truncated PNG and WebP must fail.
        assert!(!is_structurally_valid_image(
            &valid_png[..valid_png.len() - 6]
        ));
        assert!(!is_structurally_valid_image(
            &valid_webp[..valid_webp.len() - 4]
        ));
    }

    #[test]
    fn phash_between_large_and_preview_resolutions_stays_within_one_bit() {
        let large_img = RgbImage::from_fn(1600, 2000, |x, y| {
            let nx = x as f32 / 1600.0;
            let ny = y as f32 / 2000.0;
            let bg = 50.0 + 90.0 * nx + 60.0 * ny;
            let head = (nx - 0.42).powi(2) / 0.04 + (ny - 0.32).powi(2) / 0.05 < 1.0;
            let shoulder = nx > 0.2 && nx < 0.72 && ny > 0.58;
            let highlight = nx > 0.65 && ny < 0.35;
            let lum = if head {
                215.0 - 40.0 * ny
            } else if shoulder {
                95.0 + 35.0 * nx
            } else if highlight {
                230.0
            } else {
                bg
            };
            let v = lum.clamp(0.0, 255.0) as u8;
            Rgb([v, v.saturating_sub(12), v.saturating_sub(24)])
        });
        let preview_img = DynamicImage::ImageRgb8(large_img.clone())
            .resize_exact(819, 1024, FilterType::Lanczos3)
            .to_rgb8();

        let h_large = crate::phash::compute_phash_from_rgb(large_img.as_raw(), 1600, 2000).unwrap();
        let h_prev = crate::phash::compute_phash_from_rgb(preview_img.as_raw(), 819, 1024).unwrap();
        let dist = crate::phash_index::hamming_distance(h_large, h_prev);
        assert!(
            dist <= 1,
            "expected hamming <= 1, got {dist} ({h_large:#018x} vs {h_prev:#018x})"
        );
    }

    fn with_exif_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        // Minimal little-endian TIFF IFD0 carrying only the Orientation tag.
        let mut payload = b"Exif\x00\x00II\x2A\x00\x08\x00\x00\x00".to_vec();
        payload.extend_from_slice(&[0x01, 0x00]);
        payload.extend_from_slice(&[0x12, 0x01, 0x03, 0x00]);
        payload.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        payload.extend_from_slice(&orientation.to_le_bytes());
        payload.extend_from_slice(&[0x00, 0x00]);
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        let mut out = jpeg[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(
            &u16::try_from(payload.len() + 2)
                .expect("exif payload fits a JPEG segment")
                .to_be_bytes(),
        );
        out.extend_from_slice(&payload);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn decode_oriented_dimensions_reads_headers_and_honors_exif_rotation() {
        assert_eq!(decode_oriented_dimensions(b""), None);
        assert_eq!(decode_oriented_dimensions(b"not an image"), None);

        let img = RgbImage::from_fn(24, 16, |_, _| Rgb([10, 20, 30]));
        assert_eq!(
            decode_oriented_dimensions(&encode_png(img.clone())),
            Some((24, 16))
        );
        let jpeg = encode_jpeg(img);
        assert_eq!(decode_oriented_dimensions(&jpeg), Some((24, 16)));

        // EXIF Orientation 6 rotates 90 degrees, so width and height swap.
        let rotated = with_exif_orientation(&jpeg, 6);
        assert_eq!(decode_oriented_dimensions(&rotated), Some((16, 24)));
    }

    #[test]
    fn within_pixel_budget_accepts_normal_sizes_and_rejects_over_the_cap() {
        assert!(within_pixel_budget(1, 1));
        assert!(within_pixel_budget(1920, 1080));
        let over_cap = u32::try_from(MAX_IMAGE_PIXELS).expect("pixel cap fits u32") + 1;
        assert!(!within_pixel_budget(over_cap, 1));
    }
}
