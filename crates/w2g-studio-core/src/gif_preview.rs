//! Bounded animation for a single, opened photo. The grid and speculative previews stay still.

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::RenderImage;
use image::{
    AnimationDecoder as _, Delay, Frame, ImageDecoder as _, Limits, codecs::gif::GifDecoder,
};
use w2g_core::net::sina_cdn::GIF_PREVIEW_MAX_BYTES;

const MAX_FRAMES: usize = 180;
const MAX_EDGE: u32 = 4096;
const OUTPUT_EDGE: u32 = 768;
const FRAME_BYTES: u64 = 8 * 1024 * 1024;
const RETAINED_BYTES: u64 = 48 * 1024 * 1024;
// Bound decode/resize CPU as well as the final RenderImage; partial GIFs should not loop.
const WORK_BYTES: u64 = 192 * 1024 * 1024;

/// Decode composited timed BGRA frames, or keep the separately fetched still preview.
#[must_use]
pub fn decode_selected_gif(bytes: &[u8], cancelled: &AtomicBool) -> Option<Arc<RenderImage>> {
    if bytes.len() > GIF_PREVIEW_MAX_BYTES || cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let mut decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
    let canvas = decoder.total_bytes();
    if canvas == 0 || canvas > FRAME_BYTES {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(3 * FRAME_BYTES);
    decoder.set_limits(limits).ok()?;
    let (w, h) = decoder.dimensions();
    let edge = w.max(h);
    let (ow, oh) = if edge > OUTPUT_EDGE {
        (
            (w * OUTPUT_EDGE / edge).max(1),
            (h * OUTPUT_EDGE / edge).max(1),
        )
    } else {
        (w, h)
    };
    let max_frames = (MAX_FRAMES as u64)
        .min(WORK_BYTES / canvas)
        .min(RETAINED_BYTES / (4 * u64::from(ow) * u64::from(oh)));
    let mut output = Vec::new();
    for frame in decoder.into_frames() {
        if cancelled.load(Ordering::Relaxed) || output.len() as u64 >= max_frames {
            return None;
        }
        let frame = frame.ok()?;
        let delay = frame.delay();
        // A zero-delay GIF otherwise keeps scheduling immediately; preserve all positive delays.
        let delay = if delay.numer_denom_ms().0 == 0 {
            Delay::from_numer_denom_ms(100, 1)
        } else {
            delay
        };
        let raw = frame.into_buffer();
        let mut bgra = if edge > OUTPUT_EDGE {
            image::imageops::resize(&raw, ow, oh, image::imageops::Triangle)
        } else {
            raw
        };
        for pixel in bgra.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        output.push(Frame::from_parts(bgra, 0, 0, delay));
    }
    (!output.is_empty()).then(|| Arc::new(RenderImage::new(output)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage, codecs::gif::GifEncoder};

    fn encode(count: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        for i in 0..count {
            let (rgba, delay) = if i % 2 == 0 {
                ([255, 0, 0, 255], 70)
            } else {
                ([0, 0, 255, 255], 130)
            };
            encoder
                .encode_frame(Frame::from_parts(
                    RgbaImage::from_pixel(1, 1, Rgba(rgba)),
                    0,
                    0,
                    Delay::from_numer_denom_ms(delay, 1),
                ))
                .unwrap();
        }
        drop(encoder);
        bytes
    }

    #[test]
    fn preserves_distinct_frames_and_their_delays() {
        let image = decode_selected_gif(&encode(2), &AtomicBool::new(false)).unwrap();
        assert_eq!(image.frame_count(), 2);
        assert_eq!(image.as_bytes(0).unwrap(), &[0, 0, 255, 255]);
        assert_eq!(image.as_bytes(1).unwrap(), &[255, 0, 0, 255]);
        assert_eq!(image.delay(0), Delay::from_numer_denom_ms(70, 1));
        assert_eq!(image.delay(1), Delay::from_numer_denom_ms(130, 1));
    }

    #[test]
    fn rejects_over_budget_and_cancelled_animations_instead_of_looping_a_partial_gif() {
        let active = AtomicBool::new(false);
        assert!(decode_selected_gif(&encode(MAX_FRAMES + 1), &active).is_none());
        let mut bytes = encode(1);
        assert!(decode_selected_gif(&bytes, &AtomicBool::new(true)).is_none());
        bytes[6..8].copy_from_slice(&5000_u16.to_le_bytes());
        assert!(decode_selected_gif(&bytes, &active).is_none());
        bytes[6..10].copy_from_slice(&[0, 16, 0, 16]);
        assert!(decode_selected_gif(&bytes, &active).is_none());
        assert!(decode_selected_gif(b"not a gif", &active).is_none());
        assert!(decode_selected_gif(&vec![0; GIF_PREVIEW_MAX_BYTES + 1], &active).is_none());
    }
}
