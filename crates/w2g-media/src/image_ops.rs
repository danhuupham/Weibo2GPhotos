//! Pixel-buffer primitives: RGB to grayscale conversion and `INTER_AREA` resizing.

/// Convert an RGB8 pixel buffer (`src_w * src_h * 3`) to BT.601 grayscale (`u8`).
///
/// Uses fixed-point BT.601 integer coefficients (`(R * 4899 + G * 9617 + B * 1868 + 8192) >> 14`,
/// corresponding to `0.299 * R + 0.587 * G + 0.114 * B`).
#[must_use]
pub fn rgb_to_gray_u8(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 3);
    for px in rgb.as_chunks::<3>().0 {
        let r = u32::from(px[0]);
        let g = u32::from(px[1]);
        let b = u32::from(px[2]);
        let y = (r * 4899 + g * 9617 + b * 1868 + 8192) >> 14;
        out.push(y.min(255) as u8);
    }
    out
}

/// Resize a multi-channel `u8` image using `INTER_AREA` box-area interpolation.
///
/// Supports both downscaling (exact integer fast path when `src_w % dst_w == 0 && src_h % dst_h == 0`,
/// and general floating-point area weights otherwise) and upscaling (falling back to area-weighted
/// bilinear interpolation when at least one dimension grows).
///
/// # Panics
/// Panics if `src_w * src_h * channels` overflows `usize` or does not equal `src.len()`.
#[must_use]
pub fn resize_inter_area_u8(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    channels: usize,
) -> Vec<u8> {
    let expected = src_w
        .checked_mul(src_h)
        .and_then(|px| px.checked_mul(channels));
    assert_eq!(
        Some(src.len()),
        expected,
        "src buffer length {} does not match {src_w}x{src_h}x{channels} ({expected:?})",
        src.len()
    );
    if channels == 0 || dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return vec![0; dst_w.saturating_mul(dst_h).saturating_mul(channels)];
    }
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }

    if src_w >= dst_w
        && src_h >= dst_h
        && src_w.is_multiple_of(dst_w)
        && src_h.is_multiple_of(dst_h)
    {
        return resize_integer_box_downscale(src, src_w, dst_w, dst_h, channels);
    }

    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;
    let (x_tabs, y_tabs) = if src_w >= dst_w && src_h >= dst_h {
        (
            compute_area_tabs(src_w, dst_w, scale_x),
            compute_area_tabs(src_h, dst_h, scale_y),
        )
    } else {
        (
            compute_area_or_linear_tabs(src_w, dst_w, scale_x),
            compute_area_or_linear_tabs(src_h, dst_h, scale_y),
        )
    };

    apply_separable_area_taps(
        src,
        ResizeSpec {
            src_w,
            dst_w,
            dst_h,
            channels,
        },
        &x_tabs,
        &y_tabs,
    )
}

#[derive(Clone, Copy)]
struct ResizeSpec {
    src_w: usize,
    dst_w: usize,
    dst_h: usize,
    channels: usize,
}

fn resize_integer_box_downscale(
    src: &[u8],
    src_w: usize,
    dst_w: usize,
    dst_h: usize,
    channels: usize,
) -> Vec<u8> {
    let fx = src_w / dst_w;
    let src_h = src.len() / (src_w * channels);
    let fy = src_h / dst_h;
    if fx == 2 && fy == 2 && channels == 3 {
        return halve_rgb(src, src_w);
    }
    let inv_area = 1.0_f32 / (fx * fy) as f32;
    let mut dst = vec![0u8; dst_w * dst_h * channels];
    for dy in 0..dst_h {
        let sy0 = dy * fy;
        for dx in 0..dst_w {
            let sx0 = dx * fx;
            for c in 0..channels {
                let mut sum = 0u32;
                for ky in 0..fy {
                    let row_base = ((sy0 + ky) * src_w + sx0) * channels + c;
                    for kx in 0..fx {
                        sum += u32::from(src[row_base + kx * channels]);
                    }
                }
                let val = (sum as f32 * inv_area).round().clamp(0.0, 255.0) as u8;
                dst[(dy * dst_w + dx) * channels + c] = val;
            }
        }
    }
    dst
}

// The 1024 to 512 face pass is an exact 2x2 area average for even-sized previews.
fn halve_rgb(src: &[u8], src_w: usize) -> Vec<u8> {
    let mut dst = vec![0; src.len() / 4];
    for (rows, out) in src
        .chunks_exact(src_w * 6)
        .zip(dst.chunks_exact_mut(src_w / 2 * 3))
    {
        let (top, bottom) = rows.split_at(src_w * 3);
        let pairs = top.as_chunks::<6>().0.iter().zip(bottom.as_chunks::<6>().0);
        for ((a, b), pixel) in pairs.zip(out.as_chunks_mut::<3>().0) {
            for c in 0..3 {
                let sum =
                    u16::from(a[c]) + u16::from(a[c + 3]) + u16::from(b[c]) + u16::from(b[c + 3]);
                pixel[c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    dst
}

fn apply_separable_area_taps(
    src: &[u8],
    spec: ResizeSpec,
    x_tabs: &[AreaTap],
    y_tabs: &[AreaTap],
) -> Vec<u8> {
    let ResizeSpec {
        src_w,
        dst_w,
        dst_h,
        channels,
    } = spec;
    let stride = dst_w * channels;
    let mut dst = vec![0; dst_h * stride];
    let mut horizontal = vec![0.0_f32; stride];
    let mut vertical = vec![0.0_f32; stride];
    let mut cached_row = None;
    // Consecutive output rows can share their boundary source row.
    for taps in y_tabs.chunk_by(|a, b| a.di == b.di) {
        vertical.fill(0.0);
        for y in taps {
            if cached_row != Some(y.si) {
                cached_row = Some(y.si);
                horizontal.fill(0.0);
                let row = &src[y.si * src_w * channels..];
                match channels {
                    3 => filter_row(row, &mut horizontal, x_tabs, 3),
                    1 => filter_row(row, &mut horizontal, x_tabs, 1),
                    _ => filter_row(row, &mut horizontal, x_tabs, channels),
                }
            }
            for (sum, &v) in vertical.iter_mut().zip(&horizontal) {
                *sum += v * y.alpha;
            }
        }
        let out = &mut dst[taps[0].di * stride..];
        for (pixel, &v) in out.iter_mut().zip(&vertical) {
            *pixel = v.round().clamp(0.0, 255.0) as u8;
        }
    }
    dst
}

#[inline]
fn filter_row(src: &[u8], dst: &mut [f32], taps: &[AreaTap], channels: usize) {
    for tap in taps {
        for c in 0..channels {
            dst[tap.di * channels + c] += f32::from(src[tap.si * channels + c]) * tap.alpha;
        }
    }
}

struct AreaTap {
    si: usize,
    di: usize,
    alpha: f32,
}

fn compute_area_tabs(ssize: usize, dsize: usize, scale: f64) -> Vec<AreaTap> {
    let mut tabs = Vec::with_capacity(ssize * 2);
    for dx in 0..dsize {
        let fsx1 = dx as f64 * scale;
        let fsx2 = fsx1 + scale;
        let cell_width = scale.min(ssize as f64 - fsx1);

        let sx1 = fsx1.ceil() as isize;
        let sx2 = (fsx2.floor() as isize).min(ssize as isize - 1);
        let sx1_c = sx1.min(ssize as isize - 1);

        if (sx1_c as f64) - fsx1 > 1e-3 && sx1_c > 0 {
            tabs.push(AreaTap {
                si: (sx1_c - 1) as usize,
                di: dx,
                alpha: (((sx1_c as f64) - fsx1) / cell_width) as f32,
            });
        }
        for sx in sx1_c..sx2 {
            tabs.push(AreaTap {
                si: sx as usize,
                di: dx,
                alpha: (1.0 / cell_width) as f32,
            });
        }
        let rem = fsx2 - sx2 as f64;
        if rem > 1e-3 {
            let rem_clamped = if sx2 as usize >= ssize - 1 {
                rem.min(1.0)
            } else {
                rem
            };
            tabs.push(AreaTap {
                si: sx2 as usize,
                di: dx,
                alpha: (rem_clamped / cell_width) as f32,
            });
        }
    }
    tabs
}

fn compute_area_or_linear_tabs(ssize: usize, dsize: usize, scale: f64) -> Vec<AreaTap> {
    if ssize >= dsize {
        return compute_area_tabs(ssize, dsize, scale);
    }
    // Area-based upscaling weights: sx = floor(dx * scale), fx = (dx + 1) - (sx + 1) * inv_scale.
    let inv_scale = dsize as f64 / ssize as f64;
    let mut tabs = Vec::with_capacity(dsize * 2);
    for dx in 0..dsize {
        let sx = ((dx as f64 * scale).floor() as usize).min(ssize - 1);
        let raw_fx = (dx as f64 + 1.0) - (sx as f64 + 1.0) * inv_scale;
        let fx = if raw_fx <= 0.0 {
            0.0_f32
        } else {
            (raw_fx - raw_fx.floor()) as f32
        };
        if fx > 0.0 && sx + 1 < ssize {
            tabs.push(AreaTap {
                si: sx,
                di: dx,
                alpha: 1.0 - fx,
            });
            tabs.push(AreaTap {
                si: sx + 1,
                di: dx,
                alpha: fx,
            });
        } else {
            tabs.push(AreaTap {
                si: sx,
                di: dx,
                alpha: 1.0,
            });
        }
    }
    tabs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_rgb_rounds_each_channel_and_keeps_pixel_pairs_in_their_rows() {
        let src = [
            0, 1, 255, 0, 2, 255, 20, 30, 40, 24, 34, 44, 1, 2, 255, 1, 2, 255, 28, 38, 48, 32, 42,
            52,
        ];
        assert_eq!(
            resize_inter_area_u8(&src, 4, 2, 2, 1, 3),
            [1, 2, 255, 26, 36, 46]
        );
    }

    #[test]
    fn fractional_area_shares_the_middle_row_across_outputs() {
        let src = [0, 3, 6, 30, 33, 36, 60, 63, 66];
        assert_eq!(resize_inter_area_u8(&src, 3, 3, 2, 2, 1), [11, 15, 51, 55]);
    }

    #[test]
    fn test_resize_inter_area_zero_channels_returns_empty() {
        assert_eq!(resize_inter_area_u8(&[], 4, 4, 2, 2, 0), Vec::<u8>::new());
    }

    #[test]
    #[should_panic(expected = "does not match")]
    fn test_resize_inter_area_truncated_slice_panics_with_message() {
        let _ = resize_inter_area_u8(&[0u8; 3], 4, 4, 2, 2, 3);
    }
}
