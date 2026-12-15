//! 64-bit Perceptual Hash (pHash) computation via `INTER_AREA` downscale and 2D Type-II DCT.

use std::borrow::Cow;
use std::sync::LazyLock;

use crate::decode::decode_rgb8;
use crate::image_ops::{resize_inter_area_u8, rgb_to_gray_u8};

/// Default DCT hash grid dimension (`8x8 = 64` bits).
pub const DEFAULT_HASH_SIZE: usize = 8;

/// Default high-frequency DCT oversampling factor (`8 * 4 = 32x32` input).
pub const DEFAULT_HIGHFREQ_FACTOR: usize = 4;

const DEFAULT_DCT_SIDE: usize = DEFAULT_HASH_SIZE * DEFAULT_HIGHFREQ_FACTOR;

static DCT_COS_32: LazyLock<[f64; DEFAULT_DCT_SIDE * DEFAULT_DCT_SIDE]> = LazyLock::new(|| {
    let mut table = [0.0_f64; DEFAULT_DCT_SIDE * DEFAULT_DCT_SIDE];
    fill_dct_cosine_rows(&mut table, DEFAULT_DCT_SIDE, DEFAULT_DCT_SIDE);
    table
});

fn fill_dct_cosine_rows(buf: &mut [f64], n: usize, rows: usize) {
    let inv_n = 1.0 / (n as f64);
    let c0 = inv_n.sqrt();
    let ck = (2.0 * inv_n).sqrt();
    for u in 0..rows {
        let cu = if u == 0 { c0 } else { ck };
        for x in 0..n {
            buf[u * n + x] =
                cu * (std::f64::consts::PI * (2 * x + 1) as f64 * u as f64 / (2 * n) as f64).cos();
        }
    }
}

fn dct_cosine_table(n: usize, rows: usize) -> Cow<'static, [f64]> {
    if n == DEFAULT_DCT_SIDE {
        Cow::Borrowed(&DCT_COS_32[..rows * n])
    } else {
        let mut buf = vec![0.0_f64; rows * n];
        fill_dct_cosine_rows(&mut buf, n, rows);
        Cow::Owned(buf)
    }
}

/// Compute the 64-bit Perceptual Hash (pHash) from encoded image bytes.
#[must_use]
pub fn compute_phash_from_bytes(data: &[u8]) -> Option<u64> {
    let (rgb, w, h) = decode_rgb8(data)?;
    compute_phash_from_rgb(&rgb, w as usize, h as usize)
}

/// Compute the 64-bit Perceptual Hash (pHash) from an RGB8 pixel buffer (`w * h * 3`).
#[must_use]
pub fn compute_phash_from_rgb(rgb: &[u8], width: usize, height: usize) -> Option<u64> {
    if width == 0 || height == 0 || rgb.len() != width * height * 3 {
        return None;
    }
    let gray = rgb_to_gray_u8(rgb);
    compute_phash_from_gray(
        &gray,
        width,
        height,
        DEFAULT_HASH_SIZE,
        DEFAULT_HIGHFREQ_FACTOR,
    )
}

/// Compute the 64-bit Perceptual Hash (pHash) from an 8-bit grayscale buffer (`w * h`).
///
/// Resizes to `(hash_size * highfreq_factor)` square grayscale with `INTER_AREA`, computes
/// a 2D Type-II orthonormal DCT, and thresholds the top-left `hash_size x hash_size`
/// block against its median.
#[must_use]
pub fn compute_phash_from_gray(
    gray: &[u8],
    width: usize,
    height: usize,
    hash_size: usize,
    highfreq_factor: usize,
) -> Option<u64> {
    if width == 0
        || height == 0
        || hash_size == 0
        || highfreq_factor == 0
        || gray.len() != width * height
    {
        return None;
    }
    let side = hash_size * highfreq_factor;
    let resized = resize_inter_area_u8(gray, width, height, side, side, 1);
    let float_img: Vec<f32> = resized.into_iter().map(f32::from).collect();
    let low_f32 = dct_2d_ortho_top_left(&float_img, side, hash_size);

    let count = hash_size * hash_size;
    let low: Vec<f64> = low_f32.into_iter().map(f64::from).collect();

    let mut sorted = low.clone();
    sorted.sort_by(f64::total_cmp);
    let med = if count.is_multiple_of(2) {
        f64::midpoint(sorted[count / 2 - 1], sorted[count / 2])
    } else {
        sorted[count / 2]
    };

    let mut hash: u64 = 0;
    for (idx, &val) in low.iter().enumerate() {
        if idx >= 64 {
            break;
        }
        if val > med {
            hash |= 1u64 << (63 - idx);
        }
    }
    Some(hash)
}

fn dct_2d_ortho_top_left(input: &[f32], n: usize, k_dim: usize) -> Vec<f32> {
    let expected = n.checked_mul(n);
    assert_eq!(
        Some(input.len()),
        expected,
        "DCT input length {} does not match {n}x{n} ({expected:?})",
        input.len()
    );
    let rows = k_dim.min(n);
    if n == 0 || rows == 0 {
        return Vec::new();
    }
    let c = dct_cosine_table(n, rows);

    // tmp = C[0..rows, 0..n] * input
    let mut tmp = vec![0.0_f64; rows * n];
    for i in 0..rows {
        for j in 0..n {
            let mut sum = 0.0_f64;
            for k in 0..n {
                sum += c[i * n + k] * f64::from(input[k * n + j]);
            }
            tmp[i * n + j] = sum;
        }
    }

    // out = tmp * C[0..rows, 0..n]^T
    let mut out = vec![0.0_f32; rows * rows];
    for i in 0..rows {
        for j in 0..rows {
            let mut sum = 0.0_f64;
            for k in 0..n {
                sum += tmp[i * n + k] * c[j * n + k];
            }
            out[i * rows + j] = sum as f32;
        }
    }
    out
}

/// 2D orthonormal Type-II DCT on an `n x n` `f32` matrix.
///
/// # Panics
/// Panics if `n * n` overflows `usize` or `input.len() != n * n`.
#[must_use]
pub fn dct_2d_ortho_f32(input: &[f32], n: usize) -> Vec<f32> {
    dct_2d_ortho_top_left(input, n, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phash_index::hamming_distance;

    #[test]
    fn test_invalid_inputs_return_none() {
        assert_eq!(compute_phash_from_bytes(b"invalid_image_bytes"), None);
        assert_eq!(compute_phash_from_gray(&[], 0, 0, 8, 4), None);
        assert_eq!(compute_phash_from_rgb(&[], 0, 0), None);
    }

    #[test]
    fn test_inter_area_upscale_and_distinct_hashes() {
        let small: Vec<u8> = (0u8..16).map(|i| i * 16).collect();
        let up8 = resize_inter_area_u8(&small, 4, 4, 8, 8, 1);
        assert_eq!(&up8[..8], &[0, 0, 16, 16, 32, 32, 48, 48]);
        let up7 = resize_inter_area_u8(&small, 4, 4, 7, 7, 1);
        assert_eq!(&up7[..7], &[0, 4, 16, 24, 32, 44, 48]);

        let mut a = vec![0u8; 128 * 128 * 3];
        let mut b = vec![0u8; 128 * 128 * 3];
        for y in 0..128 {
            for x in 0..128 {
                let idx = (y * 128 + x) * 3;
                if (x as isize - 64).pow(2) + (y as isize - 64).pow(2) <= 40 * 40 {
                    a[idx] = 255;
                    a[idx + 1] = 255;
                    a[idx + 2] = 255;
                }
                if (20..100).contains(&x) && (20..100).contains(&y) && (x + y) % 16 < 8 {
                    b[idx] = 50;
                    b[idx + 1] = 100;
                    b[idx + 2] = 200;
                }
            }
        }
        let ha = compute_phash_from_rgb(&a, 128, 128).unwrap();
        let hb = compute_phash_from_rgb(&b, 128, 128).unwrap();
        assert!(hamming_distance(ha, hb) > 10);
    }

    #[test]
    fn test_dct_top_left_matches_full_dct_bit_for_bit() {
        let input: Vec<f32> = (0..(32 * 32)).map(|i| ((i * 37) % 256) as f32).collect();
        let full = dct_2d_ortho_f32(&input, 32);
        let top_left = dct_2d_ortho_top_left(&input, 32, 8);
        assert_eq!(top_left.len(), 64);
        for r in 0..8 {
            for c in 0..8 {
                assert_eq!(
                    top_left[r * 8 + c].to_bits(),
                    full[r * 32 + c].to_bits(),
                    "bit mismatch at ({r}, {c})"
                );
            }
        }
    }
}
