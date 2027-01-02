//! Bounded animation for a single, opened photo. The grid and speculative previews stay still.

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::thumbnails::loupe_raster::{resize_bgra_exact, rgba_to_bgra};
use gpui::RenderImage;
use image::{
    AnimationDecoder as _, Delay, Frame, ImageDecoder as _, Limits, codecs::gif::GifDecoder,
};
use w2g_core::net::sina_cdn::{GIF_PREVIEW_MAX_BYTES, SelectedGifSource};
use w2g_desktop::dashboard_cache::CdnFetcher;

const MAX_FRAMES: usize = 180;
const MAX_EDGE: u32 = 4096;
const OUTPUT_EDGE: u32 = 768;
const FRAME_BYTES: u64 = 8 * 1024 * 1024;
const RETAINED_BYTES: u64 = 48 * 1024 * 1024;
// Bound decode/resize CPU as well as the final RenderImage; partial GIFs should not loop.
const WORK_BYTES: u64 = 192 * 1024 * 1024;

/// Fetch an animation only for the opened record. A JPEG returned from a GIF
/// rendition is not an animated preview. Try smaller proportional renditions
/// after missing/over-budget/invalid media, never after denial or throttling.
/// If the sequence cannot play, keep one complete decoded GIF frame as an
/// explicitly labeled still; never return a truncated animation.
pub fn load_selected_gif(
    cdn: &dyn CdnFetcher,
    source: &SelectedGifSource,
    cancelled: &AtomicBool,
) -> Option<Arc<RenderImage>> {
    let mut work = WORK_BYTES;
    load_selected_gif_with_budget(cdn, source, cancelled, &mut work)
}

fn load_selected_gif_with_budget(
    cdn: &dyn CdnFetcher,
    source: &SelectedGifSource,
    cancelled: &AtomicBool,
    work: &mut u64,
) -> Option<Arc<RenderImage>> {
    let mut still = None;
    for candidate in source.renditions() {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        if *work < 4 {
            break;
        }
        match cdn.fetch_selected_gif(&candidate, cancelled) {
            Ok(bytes) if bytes.len() <= candidate.max_bytes() => {
                if let Some(image) = decode_gif_candidate(&bytes, cancelled, work, still.is_none())
                {
                    if image.frame_count() > 1 {
                        return Some(image);
                    }
                    if still.is_none() {
                        still = Some(image);
                    }
                }
            }
            Ok(_) => {}
            Err(error) if error.permits_smaller_rendition() => {}
            Err(_) => break,
        }
    }
    if cancelled.load(Ordering::Relaxed) {
        None
    } else {
        still
    }
}

/// Decode only complete multi-frame animations. Exposed for the independent
/// codec regressions and first-frame comparison with a still thumbnail.
#[cfg(test)]
pub(crate) fn decode_selected_gif(
    bytes: &[u8],
    cancelled: &AtomicBool,
) -> Option<Arc<RenderImage>> {
    let mut work = WORK_BYTES;
    decode_gif_candidate(bytes, cancelled, &mut work, true).filter(|image| image.frame_count() > 1)
}

/// Inspect frame descriptors without inflating compressed LZW data. An
/// over-budget candidate consumes at most one composited poster, leaving the
/// aggregate work for a smaller proportional GIF instead of decoding a prefix.
fn animation_frame_count(
    bytes: &[u8],
    max_frames: usize,
    cancelled: &AtomicBool,
) -> Result<Option<usize>, ()> {
    let mut options = gif::DecodeOptions::new();
    options.skip_frame_decoding(true);
    options.check_frame_consistency(true);
    let mut decoder = options.read_info(Cursor::new(bytes)).map_err(|_| ())?;
    let mut count = 0;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(());
        }
        match decoder.next_frame_info().map_err(|_| ())? {
            None => return Ok(Some(count)),
            Some(_) if count >= max_frames => return Ok(None),
            Some(_) => count += 1,
        }
    }
}

fn decode_gif_candidate(
    bytes: &[u8],
    cancelled: &AtomicBool,
    work: &mut u64,
    keep_still: bool,
) -> Option<Arc<RenderImage>> {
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
    let (mut ow, mut oh) = if edge > OUTPUT_EDGE {
        (
            (w * OUTPUT_EDGE / edge).max(1),
            (h * OUTPUT_EDGE / edge).max(1),
        )
    } else {
        (w, h)
    };
    // Charge one conservative EOF probe as a canvas too; never ask the
    // compositor for a frame unless the shared per-open budget permits it.
    let max_frames = MAX_FRAMES.min((*work / canvas).saturating_sub(1) as usize);
    // Invalid or out-of-canvas descriptors must not reach even the poster
    // decoder. A valid sequence exceeding the frame/work cap may still yield
    // its validated first canvas.
    let animated_count = animation_frame_count(bytes, max_frames, cancelled)
        .ok()?
        .filter(|&count| count > 1);
    let target_count = animated_count.or_else(|| keep_still.then_some(1))?;
    let mut frames = decoder.into_frames();
    let mut output: Vec<Frame> = Vec::new();
    for _ in 0..target_count {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        *work = work.checked_sub(canvas)?;
        let Some(Ok(frame)) = frames.next() else {
            break;
        };
        let delay = frame.delay();
        // A zero-delay GIF otherwise keeps scheduling immediately; preserve all positive delays.
        let delay = if delay.numer_denom_ms().0 == 0 {
            Delay::from_numer_denom_ms(100, 1)
        } else {
            delay
        };
        // Reduce all retained frames together when a longer animation would
        // exceed the pixel budget. Preserve the complete loop/delays; never
        // pretend a truncated prefix is the original animation.
        while (output.len() as u64 + 1) * 4 * u64::from(ow) * u64::from(oh) > RETAINED_BYTES {
            ow = (ow / 2).max(1);
            oh = (oh / 2).max(1);
            for saved in &mut output {
                if cancelled.load(Ordering::Relaxed) {
                    return None;
                }
                let resized = resize_bgra_exact(
                    saved.buffer().as_raw(),
                    saved.buffer().dimensions(),
                    (ow, oh),
                    RETAINED_BYTES,
                )?;
                *saved = Frame::from_parts(resized, 0, 0, saved.delay());
            }
        }
        let raw = rgba_to_bgra(frame.into_buffer());
        let bgra = if (ow, oh) != (w, h) {
            resize_bgra_exact(raw.as_raw(), (w, h), (ow, oh), RETAINED_BYTES)?
        } else {
            raw
        };
        output.push(Frame::from_parts(bgra, 0, 0, delay));
    }
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let complete = if animated_count == Some(output.len()) {
        *work = work.checked_sub(canvas)?;
        frames.next().is_none()
    } else {
        false
    };
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    if !complete {
        // Animation limits are not grounds to hide an already decoded,
        // complete composited first frame. Never loop an incomplete prefix.
        if !keep_still {
            return None;
        }
        output.truncate(1);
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
    fn transparent_subframes_and_disposal_keep_composited_bgra_colors() {
        // GIF89a, 3x1 canvas, global palette [(transparent), R, G, B].
        // Use asymmetric channels so an unintended swap or color conversion fails.
        let mut bytes = b"GIF89a\x03\x00\x01\x00\x81\x00\x00".to_vec();
        bytes.extend([0, 0, 0, 219, 37, 81, 43, 187, 109, 19, 73, 233]);
        let mut append = |left: u8, indices: &[u8], disposal: u8| {
            bytes.extend([0x21, 0xf9, 4, (disposal << 2) | 1, 7, 0, 0, 0]);
            // All frames are one pixel tall; some occupy only part of the logical screen.
            bytes.extend([0x2c, left, 0, 0, 0, indices.len() as u8, 0, 1, 0, 0, 2]);
            // The 2-bit palette uses 3-bit LZW codes: clear before each index,
            // then end. Clear resets the dictionary, keeping every code 3 bits.
            let mut packed = 0u32;
            let mut shift = 0;
            for code in indices.iter().flat_map(|&index| [4, index]).chain([5]) {
                packed |= u32::from(code) << shift;
                shift += 3;
            }
            let len = (shift as usize).div_ceil(8);
            bytes.push(len as u8);
            bytes.extend_from_slice(&packed.to_le_bytes()[..len]);
            bytes.push(0);
        };
        append(0, &[1, 2, 3], 1); // Keep red/green/blue.
        append(1, &[3], 3); // Replace green with blue; restore previous afterward.
        append(2, &[0], 2); // Transparent overlay preserves blue in this frame, then clears it.
        append(0, &[2], 1); // Replace red, retaining green and the cleared transparent pixel.
        bytes.push(0x3b);

        let image = decode_selected_gif(&bytes, &AtomicBool::new(false)).unwrap();
        let [transparent, red, green, blue] = [
            [0, 0, 0, 0],
            [81, 37, 219, 255],
            [109, 187, 43, 255],
            [233, 73, 19, 255],
        ];
        for (index, pixels) in [
            [red, green, blue],
            [red, blue, blue],
            [red, green, blue],
            [green, green, transparent],
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(image.as_bytes(index).unwrap(), pixels.as_flattened());
            assert_eq!(image.delay(index), Delay::from_numer_denom_ms(70, 1));
        }
    }

    #[test]
    fn resized_transparent_animation_keeps_the_visible_palette_without_dark_fringes() {
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        for color in [[219, 37, 81, 255], [19, 73, 233, 255]] {
            // Width > OUTPUT_EDGE triggers the resampler. Half the source
            // pixels are transparent with unrelated hidden RGB channels.
            encoder
                .encode_frame(Frame::from_parts(
                    RgbaImage::from_fn(1536, 8, |x, _| {
                        Rgba(if x % 2 == 0 { color } else { [0, 0, 0, 0] })
                    }),
                    0,
                    0,
                    Delay::from_numer_denom_ms(90, 1),
                ))
                .unwrap();
        }
        drop(encoder);
        let animated = decode_selected_gif(&bytes, &AtomicBool::new(false)).unwrap();
        assert_eq!(animated.frame_count(), 2);
        assert_eq!(
            (animated.size(0).width.0, animated.size(0).height.0),
            (768, 4)
        );
        for (i, expected) in [[81_u8, 37, 219], [233, 73, 19]].into_iter().enumerate() {
            let pixel = &animated.as_bytes(i).unwrap()[(384 + 768) * 4..(385 + 768) * 4];
            assert!((100..=155).contains(&pixel[3]), "{pixel:?}");
            assert!(
                pixel[..3]
                    .iter()
                    .zip(expected)
                    .all(|(&a, b)| a.abs_diff(b) <= 1),
                "{pixel:?}"
            );
        }
    }

    #[test]
    fn keeps_all_frames_within_the_retention_budget_by_reducing_resolution() {
        // 24 source frames at the maximum output edge would require 54 MiB.
        // Their compressed size, decoded work and frame count are all valid.
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        for i in 0..24 {
            let color = if i % 2 == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            encoder
                .encode_frame(Frame::from_parts(
                    RgbaImage::from_pixel(768, 768, Rgba(color)),
                    0,
                    0,
                    Delay::from_numer_denom_ms(70 + i * 10, 1),
                ))
                .unwrap();
        }
        drop(encoder);
        let image = decode_selected_gif(&bytes, &AtomicBool::new(false)).unwrap();
        assert_eq!(image.frame_count(), 24);
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (384, 384));
        let mut retained = 0;
        for i in 0..image.frame_count() {
            let frame = image.as_bytes(i).unwrap();
            retained += frame.len();
            assert_eq!(frame.len(), 384 * 384 * 4);
            let expected = if i % 2 == 0 {
                [0, 0, 255, 255]
            } else {
                [255, 0, 0, 255]
            };
            assert_eq!(&frame[..4], &expected);
            assert_eq!(
                image.delay(i),
                Delay::from_numer_denom_ms(70 + i as u32 * 10, 1)
            );
        }
        assert!(retained as u64 <= RETAINED_BYTES);
    }

    #[test]
    fn selected_gif_prefers_original_and_falls_back_only_for_unusable_renditions() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use w2g_core::net::sina_cdn::CdnError;

        struct Cdn {
            replies: Mutex<VecDeque<Result<Vec<u8>, CdnError>>>,
            urls: Mutex<Vec<String>>,
        }
        impl CdnFetcher for Cdn {
            fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
                self.urls.lock().unwrap().push(url.to_owned());
                self.replies.lock().unwrap().pop_front().unwrap()
            }
        }
        let source =
            SelectedGifSource::from_record("001SyntheticPidExamplg20u01hcq00", ".jpg", "uploaded")
                .unwrap();
        let expected = source
            .renditions()
            .map(|candidate| candidate.url().to_owned());
        let still = encode(1);
        let animated = encode(2);
        let cases = [
            (vec![Ok(animated.clone())], 1, true),
            (
                vec![
                    Err(CdnError::Oversized("fixture".to_owned())),
                    Ok(animated.clone()),
                ],
                2,
                true,
            ),
            (
                vec![Ok(still), Err(CdnError::Http(404)), Ok(animated.clone())],
                3,
                true,
            ),
            (
                vec![
                    Err(CdnError::InvalidImage("fixture")),
                    Ok(vec![1, 2, 3]),
                    Ok(animated.clone()),
                ],
                3,
                true,
            ),
            (vec![Err(CdnError::Http(403))], 1, false),
            (vec![Err(CdnError::Http(401))], 1, false),
            (vec![Err(CdnError::Http(429))], 1, false),
            (vec![Err(CdnError::Http(503))], 1, false),
            (vec![Err(CdnError::Fetch("disconnected".into()))], 1, false),
            (
                vec![Err(CdnError::UnexpectedContent("blocked".into()))],
                1,
                false,
            ),
        ];
        for (replies, count, success) in cases {
            let cdn = Cdn {
                replies: Mutex::new(replies.into()),
                urls: Mutex::default(),
            };
            let result = load_selected_gif(&cdn, &source, &AtomicBool::new(false));
            assert_eq!(result.is_some(), success);
            if let Some(image) = result {
                assert_eq!(image.frame_count(), 2);
                assert_ne!(image.as_bytes(0), image.as_bytes(1));
            }
            assert_eq!(cdn.urls.lock().unwrap().as_slice(), &expected[..count]);
        }
        // The first frame remains useful even if the full animation is over
        // budget and the smaller routes cannot provide a complete animation.
        let cdn = Cdn {
            replies: Mutex::new(
                vec![
                    Ok(encode(MAX_FRAMES + 1)),
                    Err(CdnError::Http(404)),
                    Err(CdnError::Http(410)),
                ]
                .into(),
            ),
            urls: Mutex::default(),
        };
        let still = load_selected_gif(&cdn, &source, &AtomicBool::new(false)).unwrap();
        assert_eq!(still.frame_count(), 1);
        assert_eq!(still.as_bytes(0).unwrap(), &[0, 0, 255, 255]);
        assert_eq!(cdn.urls.lock().unwrap().as_slice(), &expected);
        let stopped = Cdn {
            replies: Mutex::default(),
            urls: Mutex::default(),
        };
        assert!(load_selected_gif(&stopped, &source, &AtomicBool::new(true)).is_none());
        assert!(stopped.urls.lock().unwrap().is_empty());
    }

    #[test]
    fn invalid_out_of_canvas_descriptor_is_not_decoded_as_a_poster() {
        let mut bytes = encode(2);
        let descriptor = bytes.iter().position(|&byte| byte == 0x2c).unwrap();
        bytes[descriptor + 5..descriptor + 7].copy_from_slice(&4096_u16.to_le_bytes());
        let mut work = WORK_BYTES;
        assert!(decode_gif_candidate(&bytes, &AtomicBool::new(false), &mut work, true).is_none());
        assert_eq!(
            work, WORK_BYTES,
            "invalid metadata must consume no canvas work"
        );
    }

    #[test]
    fn all_renditions_share_one_compositing_budget_and_leave_work_for_smaller_gifs() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use w2g_core::net::sina_cdn::CdnError;

        struct Ladder {
            replies: Mutex<VecDeque<Vec<u8>>>,
        }
        impl CdnFetcher for Ladder {
            fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, CdnError> {
                Ok(self.replies.lock().unwrap().pop_front().unwrap())
            }
        }
        // Every full composed canvas requires 8 MiB. Each file exceeds
        // the original 192 MiB work allowance despite tiny compressed subframes.
        let mut large = encode(25);
        large[6..8].copy_from_slice(&4096_u16.to_le_bytes());
        large[8..10].copy_from_slice(&512_u16.to_le_bytes());
        let source = SelectedGifSource::from_record("fixture", ".gif", "gif").unwrap();
        let active = AtomicBool::new(false);
        let cdn = Ladder {
            replies: Mutex::new(VecDeque::from([
                large.clone(),
                large.clone(),
                large.clone(),
            ])),
        };
        let mut work = WORK_BYTES;
        let still = load_selected_gif_with_budget(&cdn, &source, &active, &mut work).unwrap();
        assert_eq!(still.frame_count(), 1);
        assert_eq!(
            work,
            WORK_BYTES - FRAME_BYTES,
            "only one large canvas decoded"
        );
        assert!(cdn.replies.lock().unwrap().is_empty());

        // A genuinely smaller final GIF can retain its entire loop. Both
        // the 25 advertised frames and an iterator EOF probe are charged.
        let mut small = encode(25);
        small[6..8].copy_from_slice(&128_u16.to_le_bytes());
        small[8..10].copy_from_slice(&64_u16.to_le_bytes());
        let cdn = Ladder {
            replies: Mutex::new(VecDeque::from([large.clone(), large, small])),
        };
        let mut work = WORK_BYTES;
        let animated = load_selected_gif_with_budget(&cdn, &source, &active, &mut work).unwrap();
        assert_eq!(animated.frame_count(), 25);
        assert_eq!(work, WORK_BYTES - FRAME_BYTES - 26 * 128 * 64 * 4);
        assert!(cdn.replies.lock().unwrap().is_empty());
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
