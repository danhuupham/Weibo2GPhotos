//! Deterministic, fictional stage portraits for the photo grid, cover sheet and full preview.
use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};
use w2g_core::net::sina_cdn::CdnError;

use crate::dashboard_cache::CdnFetcher;

#[derive(Debug)]
pub struct Artwork;

impl CdnFetcher for Artwork {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        let name = url.rsplit('/').next().unwrap_or_default();
        if name.starts_with("missing-") {
            return Err(CdnError::Fetch("Simulated missing thumbnail".into()));
        }
        let index = name
            .split('.')
            .next()
            .and_then(|stem| stem.rsplit('-').next())
            .and_then(|digits| digits.parse::<u32>().ok())
            .unwrap_or_default();
        let seed = name
            .bytes()
            .fold(17_u32, |s, b| s.wrapping_mul(31).wrapping_add(u32::from(b)));
        let edge = if url.contains("/mw2000/") || url.contains("/mw1024/") {
            900
        } else if url.contains("/mw690/") {
            690
        } else {
            360
        };
        let (w, h) = match index % 3 {
            0 => (edge, edge * 2 / 3),
            1 => (edge * 2 / 3, edge),
            _ => (edge, edge),
        };
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&stage_portrait(seed, w, h))
            .map_err(|e| CdnError::Fetch(e.to_string()))?;
        Ok(bytes)
    }
}

type Color = [f32; 3];

fn mix(a: Color, b: Color, t: f32) -> Color {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t.clamp(0., 1.))
}

// A poster-style performer framed by stage lighting. Coordinates use frame
// height for both axes so faces stay round in portrait, square and wide shots.
fn stage_portrait(seed: u32, width: u32, height: u32) -> RgbImage {
    let (backdrop, accent): (Color, Color) = match seed % 4 {
        0 => ([27., 24., 65.], [247., 135., 151.]),
        1 => ([20., 56., 71.], [130., 227., 218.]),
        2 => ([56., 31., 64.], [249., 196., 110.]),
        _ => ([28., 38., 75.], [160., 165., 253.]),
    };
    let face = match (seed / 4) % 3 {
        0 => [242., 187., 147.],
        1 => [202., 137., 101.],
        _ => [163., 103., 81.],
    };
    let ink = [30., 24., 42.];
    let center = 0.45 + (seed % 11) as f32 / 100.;
    let facing = if seed.is_multiple_of(2) { 1. } else { -1. };
    let jacket = mix(backdrop, accent, 0.32);
    let mut grain = seed;
    RgbImage::from_fn(width, height, |col, row| {
        let x = (col as f32 - center * width as f32) / height as f32 * facing;
        let y = row as f32 / height as f32;
        let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32| {
            ((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2) <= 1.
        };

        // Gelled spotlights behind the subject, then their jacket, collar,
        // face and fringe. A small microphone marks alternate concert shots.
        let beam = (1. - (x.abs() - (0.39 - y * 0.32)).abs() / (0.07 + y * 0.12)).max(0.);
        let mut color = mix(backdrop, accent, 0.12 + beam * 0.56);
        if ellipse(0., 1.1, 0.34, 0.47) {
            color = if x.abs() < (1. - y) * 0.27 {
                ink
            } else {
                jacket
            };
        }
        if x.abs() < 0.057 && (0.52..0.71).contains(&y) {
            color = mix(face, ink, 0.24);
        }
        if ellipse(0., 0.43, 0.142, 0.199) {
            color = ink;
            if ellipse(0.018, 0.45, 0.113, 0.166) && y > 0.352 + x * 0.43 {
                color = if ellipse(0.073, 0.446, 0.012, 0.006) {
                    ink
                } else {
                    mix(face, accent, 0.12)
                };
            }
        }
        if seed.is_multiple_of(2)
            && (ellipse(0.16, 0.55, 0.026, 0.032)
                || ((0.56..0.82).contains(&y) && (x - 0.16 - (y - 0.56) * 0.34).abs() < 0.008))
        {
            color = ink;
        }
        grain = grain.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (grain >> 24) as f32 / 255. - 0.5;
        Rgb(color.map(|c| (c + 6. * noise) as u8))
    })
}

#[test]
fn artwork_is_local_repeatable_and_respects_the_thumbnail_size() {
    let url = "https://example.invalid/mw690/demo-1-00001.jpg";
    let grid = Artwork.fetch_bytes(url).unwrap();
    assert_eq!(grid, Artwork.fetch_bytes(url).unwrap());
    assert_eq!(image::load_from_memory(&grid).unwrap().height(), 690);
    assert!(Artwork.fetch_bytes("missing-1.jpg").is_err());
}
