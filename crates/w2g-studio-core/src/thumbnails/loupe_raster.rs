//! Raster-only Loupe fitting and resampling; cached source pixels are never mutated.

use image::{
    GenericImageView, ImageBuffer, Rgba, RgbaImage,
    imageops::{self, FilterType},
};

/// Fit within requested physical bounds, without any upscaling.
fn fit_dimensions((w, h): (u32, u32), (tw, th): (u32, u32)) -> Option<(u32, u32)> {
    if w == 0 || h == 0 || tw == 0 || th == 0 || (w <= tw && h <= th) {
        return None;
    }
    let (w, h, tw, th) = (u64::from(w), u64::from(h), u64::from(tw), u64::from(th));
    let (w, h) = if tw * h <= th * w {
        (tw, (h * tw / w).max(1))
    } else {
        ((w * th / h).max(1), th)
    };
    Some((w as u32, h as u32))
}

/// Expose straight BGRA source pixels to image's alpha-aware resampler without
/// allocating a full-size floating point copy.
struct Premultiplied<'a>(&'a ImageBuffer<Rgba<u8>, &'a [u8]>);

impl GenericImageView for Premultiplied<'_> {
    type Pixel = Rgba<f32>;

    fn dimensions(&self) -> (u32, u32) {
        self.0.dimensions()
    }

    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let [b, g, r, a] = self.0.get_pixel(x, y).0;
        let a = f32::from(a) / 255.;
        Rgba([
            f32::from(b) / 255. * a,
            f32::from(g) / 255. * a,
            f32::from(r) / 255. * a,
            a,
        ])
    }
}

fn normalized_byte(value: f32) -> u8 {
    (value.clamp(0., 1.) * 255.).round() as u8
}

/// Downsample interleaved BGRA bytes, or return None when no resize is needed
/// or a new raster would exceed the temporary allocation budget.
pub(super) fn resize_bgra(
    bytes: &[u8],
    dimensions: (u32, u32),
    bounds: (u32, u32),
    budget: u64,
) -> Option<RgbaImage> {
    let target = fit_dimensions(dimensions, bounds)?;
    resize_bgra_exact(bytes, dimensions, target, budget)
}

/// RenderImage expects BGRA; decoder pixels are RGBA. Share the conversion so
/// posters and every animated frame use the same channel ordering.
pub(crate) fn rgba_to_bgra(mut image: RgbaImage) -> RgbaImage {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    image
}

/// Resize to the already chosen exact animation canvas. Every frame must have
/// identical dimensions, including after reducing the retained-frame budget.
pub(crate) fn resize_bgra_exact(
    bytes: &[u8],
    dimensions: (u32, u32),
    (target_w, target_h): (u32, u32),
    budget: u64,
) -> Option<RgbaImage> {
    if target_w == 0 || target_h == 0 || target_w > dimensions.0 || target_h > dimensions.1 {
        return None;
    }
    let view = ImageBuffer::<Rgba<u8>, _>::from_raw(dimensions.0, dimensions.1, bytes)?;
    let target_pixels = u64::from(target_w) * u64::from(target_h);
    let output_bytes = target_pixels.saturating_mul(4);
    if output_bytes > budget {
        return None;
    }

    // image::imageops::resize allocates a four-channel f32 intermediate with
    // source width and requested height, plus a row of filter coefficients.
    let intermediate = u64::from(dimensions.0)
        .saturating_mul(u64::from(target_h))
        .saturating_mul(16);
    let weights = u64::from(dimensions.0.max(dimensions.1)) * 8; // allow Vec capacity growth
    if view.pixels().all(|p| p.0[3] == 255) {
        return if intermediate
            .saturating_add(output_bytes)
            .saturating_add(weights)
            <= budget
        {
            Some(imageops::resize(
                &view,
                target_w,
                target_h,
                FilterType::Lanczos3,
            ))
        } else if u64::from(dimensions.0) * u64::from(dimensions.1)
            <= u64::from(u32::MAX).div_ceil(256)
        {
            // Integer-area thumbnail averaging needs only its output allocation;
            // bound the sum of the input's byte channels to prevent overflow.
            Some(imageops::thumbnail(&view, target_w, target_h))
        } else {
            None
        };
    }

    let float_output = target_pixels.saturating_mul(16);
    if intermediate
        .saturating_add(float_output)
        .saturating_add(weights)
        > budget
        || float_output.saturating_add(output_bytes) > budget
    {
        // Large translucent sources can retain GPU scaling rather than
        // exceed the cache's allocation budget or blend hidden RGB.
        return None;
    }
    let scaled = imageops::resize(
        &Premultiplied(&view),
        target_w,
        target_h,
        FilterType::Lanczos3,
    );
    Some(straight_pixels(scaled))
}

fn straight_pixels(scaled: ImageBuffer<Rgba<f32>, Vec<f32>>) -> RgbaImage {
    RgbaImage::from_fn(scaled.width(), scaled.height(), |x, y| {
        let [b, g, r, a] = scaled.get_pixel(x, y).0;
        let alpha = normalized_byte(a);
        if alpha == 0 {
            Rgba([0, 0, 0, 0])
        } else {
            Rgba([
                normalized_byte(b / a),
                normalized_byte(g / a),
                normalized_byte(r / a),
                alpha,
            ])
        }
    })
}

/// The gallery's crop policy guarantees at most 690×2300 or a 1024×512
/// output. If Lanczos' intermediate exceeds the budget, average the same
/// premultiplied view into that bounded output, without a full float copy.
pub(super) fn resize_translucent_gallery(
    image: &RgbaImage,
    (width, height): (u32, u32),
) -> RgbaImage {
    let dims = image.dimensions();
    const BUDGET: u64 = 4096 * 4096 * 4;
    if let Some(scaled) = resize_bgra_exact(image.as_raw(), dims, (width, height), BUDGET) {
        return scaled;
    }
    debug_assert!(u64::from(width) * u64::from(height) * 20 <= BUDGET);
    let view = ImageBuffer::<Rgba<u8>, _>::from_raw(dims.0, dims.1, image.as_raw().as_slice())
        .expect("valid RGBA pixel buffer");
    straight_pixels(imageops::thumbnail(&Premultiplied(&view), width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUDGET: u64 = 4096 * 4096 * 4;

    #[test]
    fn translucent_gallery_uses_the_same_alpha_and_channel_order_as_animated_frames() {
        let source = RgbaImage::from_fn(80, 102, |x, _| {
            Rgba(if x % 2 == 0 {
                [219, 37, 81, 255]
            } else {
                [0, 0, 0, 0]
            })
        });
        let poster = rgba_to_bgra(resize_translucent_gallery(&source, (40, 51)));
        let animated = rgba_to_bgra(source);
        let frame = resize_bgra_exact(animated.as_raw(), (80, 102), (40, 51), BUDGET).unwrap();
        assert_eq!(poster, frame);
        let pixel = frame.get_pixel(20, 20).0;
        assert!((100..=155).contains(&pixel[3]));
        assert!(
            pixel[..3]
                .iter()
                .zip([81_u8, 37, 219])
                .all(|(&a, b)| a.abs_diff(b) <= 1)
        );
    }

    #[test]
    fn still_fit_reduces_both_axes_and_never_enlarges() {
        let pixels = RgbaImage::from_pixel(200, 120, Rgba([31, 53, 173, 255]));
        let scaled = resize_bgra(pixels.as_raw(), (200, 120), (100, 100), BUDGET).unwrap();
        assert_eq!(scaled.dimensions(), (100, 60));
        assert!(
            scaled
                .pixels()
                .all(|pixel| *pixel == Rgba([31, 53, 173, 255]))
        );
        assert!(resize_bgra(pixels.as_raw(), (200, 120), (400, 400), BUDGET).is_none());
        assert!(resize_bgra(pixels.as_raw(), (200, 120), (0, 100), BUDGET).is_none());
        assert_eq!(
            fit_dimensions((800, 12_000), (600, 100_000)),
            Some((600, 9000))
        );
        assert_eq!(fit_dimensions((1, 16_384), (1, 800)), Some((1, 800)));
    }

    #[test]
    fn still_fit_antialiases_high_frequency_pixels() {
        let pixels = RgbaImage::from_fn(128, 64, |x, y| {
            let level = if (x + y).is_multiple_of(2) { 255 } else { 0 };
            Rgba([level, 97, 255 - level, 255])
        });
        let scaled = resize_bgra(pixels.as_raw(), (128, 64), (32, 16), BUDGET).unwrap();
        // Exclude the outermost kernel-support pixel; a checkerboard minified
        // without a low-pass filter aliases into stripes/solid black or white.
        for y in 1..15 {
            for x in 1..31 {
                let [b, g, r, a] = scaled.get_pixel(x, y).0;
                assert!((122..=133).contains(&b) && (122..=133).contains(&r));
                assert_eq!((g, a), (97, 255));
            }
        }
    }

    #[test]
    fn still_fit_respects_temporary_budget_for_opaque_and_translucent_images() {
        let opaque = RgbaImage::from_fn(128, 64, |x, y| {
            Rgba([
                if (x + y).is_multiple_of(2) { 255 } else { 0 },
                53,
                173,
                255,
            ])
        });
        // The output fits (2,048 bytes) but the Lanczos intermediate alone
        // would take 32 KiB. The bounded opaque-area fallback still antialiases.
        let output = resize_bgra(opaque.as_raw(), (128, 64), (32, 16), 2048).unwrap();
        assert_eq!(output.dimensions(), (32, 16));
        assert!(
            output
                .pixels()
                .all(|pixel| *pixel == Rgba([128, 53, 173, 255]))
        );
        let translucent = RgbaImage::from_pixel(128, 64, Rgba([11, 22, 33, 100]));
        let scaled = resize_bgra(translucent.as_raw(), (128, 64), (32, 16), BUDGET).unwrap();
        assert!(
            scaled
                .pixels()
                .all(|pixel| *pixel == Rgba([11, 22, 33, 100]))
        );
        assert!(resize_bgra(translucent.as_raw(), (128, 64), (32, 16), 2048).is_none());
        assert!(resize_bgra(opaque.as_raw(), (128, 64), (32, 16), 2047).is_none());
    }

    #[test]
    fn still_fit_does_not_bleed_hidden_rgb_into_translucent_edges() {
        let pixels = RgbaImage::from_fn(128, 64, |x, _| {
            if x < 65 {
                Rgba([200, 40, 10, 255])
            } else {
                Rgba([0, 250, 250, 0])
            }
        });
        let scaled = resize_bgra(pixels.as_raw(), (128, 64), (32, 16), BUDGET).unwrap();
        let mut translucent = 0;
        for pixel in scaled.pixels() {
            let [b, g, r, a] = pixel.0;
            if (20..=235).contains(&a) {
                translucent += 1;
                assert_eq!(
                    (b, g, r),
                    (200, 40, 10),
                    "transparent pixels must not tint edge"
                );
            }
        }
        assert!(
            translucent > 0,
            "fixture must actually contain antialiased pixels"
        );
    }
}
