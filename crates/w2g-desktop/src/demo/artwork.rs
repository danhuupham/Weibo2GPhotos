//! Deterministic landscape illustrations for the photo grid, cover sheet and full preview.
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
        let edge = if url.contains("/mw1024/") { 900 } else { 360 };
        let (w, h) = match index % 3 {
            0 => (edge, edge * 2 / 3),
            1 => (edge * 2 / 3, edge),
            _ => (edge, edge),
        };
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&landscape(seed, w, h))
            .map_err(|e| CdnError::Fetch(e.to_string()))?;
        Ok(bytes)
    }
}

type Color = [f32; 3];

fn mix(a: Color, b: Color, t: f32) -> Color {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t.clamp(0., 1.))
}

fn landscape(seed: u32, width: u32, height: u32) -> RgbImage {
    let (sky, horizon, rock): (Color, Color, Color) = match seed % 6 {
        0 => ([27., 86., 132.], [255., 215., 139.], [16., 58., 77.]),
        1 => ([100., 72., 144.], [255., 158., 124.], [38., 26., 74.]),
        2 => ([21., 115., 136.], [222., 239., 170.], [6., 55., 62.]),
        3 => ([26., 31., 76.], [151., 161., 220.], [6., 19., 50.]),
        4 => ([192., 79., 77.], [255., 215., 151.], [84., 35., 50.]),
        _ => ([102., 145., 177.], [255., 241., 221.], [50., 72., 92.]),
    };
    let mut canvas = RgbImage::new(width, height);
    let phase = (seed % 813) as f32 / 37.;
    let sun_x = 0.5 + phase.sin() * 0.27;
    let sun_y = 0.31 + phase.cos() * 0.10;
    let sun = [255., 248., 213.];
    let mut grain = seed;
    for col in 0..width {
        let x = col as f32 / width as f32;
        let dx = (x - sun_x) * width as f32 / height as f32;
        let ridges = [0., 1., 2., 3.].map(|layer| {
            let a = phase + layer * 3.7 + x * (5. + layer);
            0.44 + 0.087 * layer
                + 0.082 * a.sin()
                + 0.035 * (a * 2.7).sin()
                + 0.013 * (a * 8.).cos()
                + 0.005 * (a * 31.).sin()
        });
        for row in 0..height {
            let y = row as f32 / height as f32;
            grain = grain.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (grain >> 24) as f32 / 255. - 0.5;
            let distance = dx * dx + (y - sun_y).powi(2);
            let mut color = mix(sky, horizon, y * 1.8);
            color = mix(
                color,
                sun,
                if distance < 0.006 {
                    1.
                } else {
                    0.009 / (distance + 0.012)
                },
            );
            for (line, weight) in ridges.into_iter().zip([0.32, 0.53, 0.76, 1.]) {
                if y > line {
                    color = mix(horizon, rock, weight);
                }
            }
            if y > 0.78 && seed.is_multiple_of(2) {
                let ripple = (y * 390. + phase).sin() + noise * 0.4;
                color = mix(horizon, rock, (y - 0.7) * 2.8 + ripple * 0.04);
                if (dx + ripple * 0.05).abs() < 0.06 && ripple > 0. {
                    color = mix(color, sun, 0.7);
                }
            }
            canvas.put_pixel(col, row, Rgb(color.map(|c| (c + 6. * noise) as u8)));
        }
    }
    canvas
}

#[test]
fn artwork_is_local_repeatable_and_respects_the_thumbnail_size() {
    let url = "https://example.invalid/orj360/demo-1-00001.jpg";
    let grid = Artwork.fetch_bytes(url).unwrap();
    assert_eq!(grid, Artwork.fetch_bytes(url).unwrap());
    assert_eq!(image::load_from_memory(&grid).unwrap().height(), 360);
    assert!(Artwork.fetch_bytes("missing-1.jpg").is_err());
}
