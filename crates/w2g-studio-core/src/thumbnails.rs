//! Bounded Sina thumbnail loading shared by Photos and the Albums Cover Sheet.

use std::io::Cursor;
use std::sync::Arc;

use gpui::RenderImage;
use image::{DynamicImage, Frame, ImageDecoder, ImageReader, Limits, imageops::FilterType};
use w2g_core::net::sina_cdn::{CdnClient, CdnError, ThumbSize};
use w2g_core::sina_cdn::{legacy_sina_preview_url, stored_width_preview_url};

use w2g_desktop::dashboard_cache::{CdnFetcher, DashboardState};

struct UnavailableCdn;

impl CdnFetcher for UnavailableCdn {
    fn fetch_bytes(&self, _url: &str) -> Result<Vec<u8>, CdnError> {
        Err(CdnError::Fetch("HTTP client unavailable".to_owned()))
    }
}

#[must_use]
pub fn cdn_fetcher(runtime: &w2g_desktop::runtime::DesktopRuntime) -> Arc<dyn CdnFetcher> {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    if let Some(cdn) = &runtime.fixture_cdn {
        return Arc::clone(cdn);
    }
    #[cfg(not(any(
        feature = "studio-demo",
        all(feature = "gpui-ui-test", debug_assertions)
    )))]
    let _ = runtime;
    #[cfg(feature = "studio-demo")]
    if runtime.is_demo() {
        return Arc::new(w2g_desktop::demo::Artwork);
    }
    match CdnClient::try_new() {
        Ok(client) => Arc::new(client),
        Err(_) => Arc::new(UnavailableCdn),
    }
}

pub fn load_thumbnail(
    dashboard: &DashboardState,
    pid: &str,
    ext: Option<&str>,
    size: ThumbSize,
) -> Result<Arc<RenderImage>, String> {
    fetch_thumbnail(dashboard, pid, ext, Rendition::Standard(size)).map_err(|err| err.to_string())
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LoupeSize {
    Standard,
    Long,
}

impl LoupeSize {
    #[must_use]
    pub fn from_dimensions(width: Option<i64>, height: Option<i64>) -> Self {
        match (width, height) {
            (Some(w), Some(h)) if w > 0 && h > w.saturating_mul(2) => Self::Long,
            _ => Self::Standard,
        }
    }
}

/// An oversized speculative preview is deferred, not a failure or a lower-quality cache hit.
pub fn load_loupe_preview(
    dashboard: &DashboardState,
    pid: &str,
    ext: &str,
    size: LoupeSize,
    selected: bool,
) -> Result<Option<Arc<RenderImage>>, String> {
    let rendition = Rendition::Loupe { size, selected };
    match fetch_thumbnail(dashboard, pid, Some(ext), rendition) {
        Ok(image) => Ok(Some(image)),
        Err(CdnError::Oversized(_)) if !selected => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// Minimum width-to-height ratio shared by the gallery crop and masonry layout.
pub const MIN_TILE_ASPECT: f32 = 3. / 10.;
/// The largest decoded still must fit in the Loupe's entire preview cache.
pub const LOUPE_MAX_PIXELS: u32 = 4096 * 4096;

pub fn load_gallery_thumbnail(
    dashboard: &DashboardState,
    pid: &str,
    ext: Option<&str>,
    pixel_width: u32,
) -> Result<Arc<RenderImage>, String> {
    fetch_thumbnail(dashboard, pid, ext, Rendition::Gallery(pixel_width))
        .map_err(|err| err.to_string())
}

#[derive(Clone, Copy)]
enum Rendition {
    Gallery(u32),
    Loupe { size: LoupeSize, selected: bool },
    Standard(ThumbSize),
}

impl Rendition {
    fn source(self) -> ThumbSize {
        match self {
            Self::Gallery(_) => ThumbSize::Medium,
            Self::Loupe { size, .. } => match size {
                LoupeSize::Standard => ThumbSize::Loupe,
                LoupeSize::Long => ThumbSize::Preview,
            },
            Self::Standard(size) => size,
        }
    }

    fn resize(self, image: DynamicImage) -> DynamicImage {
        if let Self::Gallery(pixel_width) = self {
            // Crop the oriented source first so the discarded tail never costs tile detail.
            let width = image.width();
            let height = (width as f32 / MIN_TILE_ASPECT).round() as u32;
            let image = if image.height() > height {
                image.crop_imm(0, 0, width, height)
            } else {
                image
            };
            // Cover uses only the center of a panorama, so preserve its short edge.
            let target = if width > 2 * image.height() {
                1024
            } else {
                pixel_width.clamp(1, 690)
            };
            return if width > target {
                image.resize(target, image.height(), FilterType::Lanczos3)
            } else {
                image
            };
        }
        let edge = match self.source() {
            ThumbSize::Loupe => return fit_preview(image, 16384., LOUPE_MAX_PIXELS),
            ThumbSize::Preview if matches!(self, Self::Loupe { .. }) => {
                return fit_preview(image, 16384., LOUPE_MAX_PIXELS);
            }
            ThumbSize::Preview if image.height() > 2 * image.width() => {
                return fit_preview(image, 8192., 1280 * 1280);
            }
            ThumbSize::Preview => 1280,
            ThumbSize::Small => 300,
            ThumbSize::Grid => 360,
            ThumbSize::Medium => 690,
        };
        if image.width() > edge || image.height() > edge {
            image.resize(edge, edge, FilterType::Triangle)
        } else {
            image
        }
    }
}

fn fit_preview(image: DynamicImage, max_edge: f64, max_pixels: u32) -> DynamicImage {
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let scale = (max_edge / w.max(h)).min((f64::from(max_pixels) / (w * h)).sqrt());
    if scale >= 1. {
        return image;
    }
    // Round down so a long strip retains as much width as the cache permits.
    image.resize_exact(
        ((w * scale) as u32).max(1),
        ((h * scale) as u32).max(1),
        FilterType::CatmullRom,
    )
}

fn fetch_thumbnail(
    dashboard: &DashboardState,
    pid: &str,
    ext: Option<&str>,
    rendition: Rendition,
) -> Result<Arc<RenderImage>, CdnError> {
    // Width-suffixed records already identify the historical JPEG route. They
    // are not canonical path segments and must not acquire another suffix.
    if matches!(rendition, Rendition::Gallery(_) | Rendition::Loupe { .. })
        && let Some(url) = ext.and_then(|ext| stored_width_preview_url(pid, ext))
    {
        let bytes = dashboard.cdn.fetch_bytes(&url)?;
        return decode_thumbnail(&bytes, rendition, true).map_err(CdnError::Fetch);
    }
    let mut source = rendition.source();
    let prefetch = matches!(
        rendition,
        Rendition::Loupe {
            selected: false,
            ..
        }
    );
    loop {
        let (url, resolved_ext) = dashboard
            .resolve_thumb_url_with_ext_blocking(pid, ext, source)
            .map_err(CdnError::Fetch)?
            .ok_or_else(|| CdnError::Fetch("unknown pid".to_owned()))?;
        let fetched = if matches!(rendition, Rendition::Loupe { selected: true, .. }) {
            dashboard.cdn.fetch_selected_preview(&url)
        } else {
            dashboard.cdn.fetch_bytes(&url)
        };
        if source == rendition.source()
            && matches!(&fetched, Err(CdnError::Http(404 | 410)))
            && let Some(legacy) = legacy_sina_preview_url(pid, &resolved_ext)
        {
            // Only the first canonical rendition can select this one historical
            // route. Its result is final; never probe further sizes or shards.
            let bytes = dashboard.cdn.fetch_bytes(&legacy)?;
            return decode_thumbnail(&bytes, rendition, true).map_err(CdnError::Fetch);
        }
        let error = match fetched {
            Ok(bytes) => match decode_thumbnail(&bytes, rendition, source != ThumbSize::Small) {
                Ok(image) => return Ok(image),
                Err(error) => CdnError::Fetch(error),
            },
            Err(error @ CdnError::Oversized(_)) if prefetch => return Err(error),
            Err(error) if error.permits_smaller_rendition() => error,
            Err(error) => return Err(error),
        };
        // Only the gallery can use a potentially cropped last resort.
        source = match source {
            ThumbSize::Loupe => ThumbSize::Preview,
            ThumbSize::Preview => ThumbSize::Medium,
            ThumbSize::Medium if matches!(rendition, Rendition::Gallery(_)) => ThumbSize::Grid,
            _ => return Err(error),
        };
    }
}

fn decode_thumbnail(
    bytes: &[u8],
    rendition: Rendition,
    apply_orientation: bool,
) -> Result<Arc<RenderImage>, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| format!("decode failed: {err}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits.clone());
    let decode_error = |err| format!("decode failed: {err}");
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    // Account for the decoded image before applying the decoder's remaining allocation limit.
    limits
        .reserve(decoder.total_bytes())
        .map_err(decode_error)?;
    decoder.set_limits(limits).map_err(decode_error)?;
    let orientation = if apply_orientation {
        decoder.orientation().ok()
    } else {
        None
    };
    let mut image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    let mut bgra = rendition.resize(image).into_rgba8();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([Frame::new(bgra)])))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
            width,
            height,
            Rgba([11, 22, 33, 255]),
        ));
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        png.into_inner()
    }

    #[test]
    fn invalid_images_fail_and_valid_pixels_use_gpunative_order() {
        let small = Rendition::Standard(ThumbSize::Small);
        assert!(decode_thumbnail(b"not an image", small, false).is_err());
        let render = decode_thumbnail(&png(1, 1), small, false).expect("decode the synthetic PNG");
        assert_eq!(render.as_bytes(0), Some([33, 22, 11, 255].as_slice()));
    }

    #[derive(Default)]
    struct MockRenditions {
        large: Option<Vec<u8>>,
        preview: Option<Vec<u8>>,
        medium: Option<Vec<u8>>,
        grid: Option<Vec<u8>>,
        requests: Mutex<Vec<String>>,
    }

    impl CdnFetcher for MockRenditions {
        fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
            let dir = url.split('/').nth(3).unwrap();
            self.requests.lock().unwrap().push(dir.to_owned());
            match dir {
                "mw2000" => &self.large,
                "mw1024" => &self.preview,
                "mw690" => &self.medium,
                "orj360" => &self.grid,
                other => panic!("unexpected rendition: {other}"),
            }
            .clone()
            .ok_or_else(|| CdnError::Oversized("fixture".into()))
        }
    }

    #[test]
    fn gallery_uses_mw690_and_bounds_retained_pixels() {
        let home = tempfile::tempdir().unwrap();
        for (source, expected) in [
            ((160, 2560), (160, 533)),
            ((2560, 160), (1024, 64)),
            ((900, 900), (690, 690)),
            ((600, 900), (600, 900)),
            ((40, 20), (40, 20)),
        ] {
            let cdn = Arc::new(MockRenditions {
                medium: Some(png(source.0, source.1)),
                ..Default::default()
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let render = load_gallery_thumbnail(&dashboard, "poster", Some("png"), 690).unwrap();
            let size = render.size(0);
            assert_eq!((size.width.0, size.height.0), expected);
            assert_eq!(
                render.as_bytes(0).unwrap().len(),
                (expected.0 * expected.1 * 4) as usize
            );
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw690"]);
        }
    }

    #[test]
    fn scrolling_the_gallery_only_decodes_the_first_frame_of_a_gif() {
        let mut bytes = Vec::new();
        {
            let mut gif = image::codecs::gif::GifEncoder::new(&mut bytes);
            for color in [[255, 0, 0, 255], [0, 255, 0, 255]] {
                gif.encode_frame(Frame::new(RgbaImage::from_pixel(3, 5, Rgba(color))))
                    .unwrap();
            }
        }
        let render = decode_thumbnail(&bytes, Rendition::Gallery(690), true).unwrap();
        assert_eq!(render.frame_count(), 1);
        assert_eq!(&render.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn gallery_crops_only_the_top_of_long_portraits_at_source_width() {
        for (width, height) in [(690, 2300), (600, 2000)] {
            let strip = DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height * 2, |_, y| {
                Rgba([u8::from(y < height), 0, 0, 255])
            }));
            let cropped = Rendition::Gallery(690).resize(strip).into_rgba8();
            assert_eq!(cropped.dimensions(), (width, height));
            assert!(cropped.pixels().all(|pixel| pixel.0[0] == 1));
        }
    }

    #[test]
    fn gallery_recovers_from_unusable_mw690_with_orj360() {
        let home = tempfile::tempdir().unwrap();
        for medium in [None, Some(b"\xff\xd8\xff\xe0\0\x10JFIF".to_vec())] {
            let cdn = Arc::new(MockRenditions {
                medium,
                grid: Some(png(20, 30)),
                ..Default::default()
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let render = load_gallery_thumbnail(&dashboard, "poster", Some("png"), 690).unwrap();
            assert_eq!(render.as_bytes(0).unwrap().len(), 20 * 30 * 4);
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "orj360"]);
        }
    }

    #[test]
    fn ordinary_loupe_recovers_with_mw1024_before_trying_mw690() {
        let home = tempfile::tempdir().unwrap();
        for large in [None, Some(b"corrupt".to_vec())] {
            let cdn = Arc::new(MockRenditions {
                large,
                preview: Some(png(1024, 512)),
                ..Default::default()
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let image = load_loupe_preview(&dashboard, "photo", "png", LoupeSize::Standard, true)
                .unwrap()
                .unwrap();
            assert_eq!(image.size(0).width.0, 1024);
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw2000", "mw1024"]);
        }
    }

    #[test]
    fn oversized_prefetch_defers_until_selection_then_uses_full_frame_medium() {
        let home = tempfile::tempdir().unwrap();
        let cdn = Arc::new(MockRenditions {
            medium: Some(png(320, 4400)),
            ..Default::default()
        });
        let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
        for size in [LoupeSize::Long, LoupeSize::Standard] {
            assert!(
                load_loupe_preview(&dashboard, "poster", "png", size, false)
                    .unwrap()
                    .is_none()
            );
            let image = load_loupe_preview(&dashboard, "poster", "png", size, true)
                .unwrap()
                .unwrap();
            let actual = image.size(0);
            assert_eq!((actual.width.0, actual.height.0), (320, 4400));
        }
        assert_eq!(
            *cdn.requests.lock().unwrap(),
            [
                "mw1024", "mw1024", "mw690", "mw2000", "mw2000", "mw1024", "mw690"
            ]
        );
    }

    #[test]
    fn only_known_portraits_over_twice_as_tall_as_wide_are_long() {
        for (w, h) in [
            (None, Some(20)),
            (Some(10), None),
            (Some(0), Some(10)),
            (Some(10), Some(20)),
            (Some(i64::MAX), Some(i64::MAX)),
        ] {
            assert_eq!(LoupeSize::from_dimensions(w, h), LoupeSize::Standard);
        }
        assert_eq!(
            LoupeSize::from_dimensions(Some(10), Some(21)),
            LoupeSize::Long
        );
    }

    #[test]
    fn loupe_preserves_the_same_detail_for_selected_and_prefetched_photos() {
        let home = tempfile::tempdir().unwrap();
        for (size, dir, dims) in [
            (LoupeSize::Standard, "mw2000", (2000, 1000)),
            (LoupeSize::Long, "mw1024", (500, 4200)),
        ] {
            let cdn = Arc::new(MockRenditions {
                large: (size == LoupeSize::Standard).then(|| png(dims.0, dims.1)),
                preview: (size == LoupeSize::Long).then(|| png(dims.0, dims.1)),
                ..Default::default()
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            for selected in [false, true] {
                let image = load_loupe_preview(&dashboard, "poster", "png", size, selected)
                    .unwrap()
                    .unwrap();
                let actual = image.size(0);
                assert_eq!(
                    (actual.width.0, actual.height.0),
                    (dims.0 as i32, dims.1 as i32)
                );
            }
            assert_eq!(*cdn.requests.lock().unwrap(), [dir, dir]);
        }
    }

    #[test]
    fn long_jpeg_retains_detail_within_the_preview_cache_budget() {
        let mut jpeg = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(799, 16380)
            .write_to(&mut jpeg, ImageFormat::Jpeg)
            .unwrap();
        let render = decode_thumbnail(
            jpeg.get_ref(),
            Rendition::Loupe {
                size: LoupeSize::Long,
                selected: true,
            },
            true,
        )
        .unwrap();
        let size = render.size(0);
        assert_eq!((size.width.0, size.height.0), (799, 16380));
    }

    #[test]
    fn only_missing_http_statuses_can_try_other_renditions() {
        struct Http(u16, Mutex<Vec<String>>);
        impl CdnFetcher for Http {
            fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
                self.1
                    .lock()
                    .unwrap()
                    .push(url.split('/').nth(3).unwrap().to_owned());
                Err(CdnError::Http(self.0))
            }
        }
        let home = tempfile::tempdir().unwrap();
        for code in [401, 403, 404, 410, 418, 429, 503] {
            for loupe in [true, false] {
                let cdn = Arc::new(Http(code, Mutex::default()));
                let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
                let result = if loupe {
                    load_loupe_preview(&dashboard, "poster", "jpg", LoupeSize::Standard, true)
                        .map(Option::unwrap)
                } else {
                    load_gallery_thumbnail(&dashboard, "poster", Some("jpg"), 690)
                };
                assert_eq!(result.err(), Some(format!("HTTP {code}")));
                let expected: &[&str] = match (code, loupe) {
                    (404 | 410, true) => &["mw2000", "mw1024", "mw690"],
                    (404 | 410, false) => &["mw690", "orj360"],
                    (_, true) => &["mw2000"],
                    (_, false) => &["mw690"],
                };
                assert_eq!(*cdn.1.lock().unwrap(), expected);
            }
        }
    }

    #[test]
    fn denial_on_intermediate_loupe_rendition_stops_the_chain() {
        struct Denied(u16);
        impl CdnFetcher for Denied {
            fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
                match url.split('/').nth(3) {
                    Some("mw2000") => Err(CdnError::Http(404)),
                    Some("mw1024") => Err(CdnError::Http(self.0)),
                    _ => panic!("unexpected fallback after denial: {url}"),
                }
            }
        }
        let home = tempfile::tempdir().unwrap();
        for code in [403, 429] {
            let dashboard =
                DashboardState::new(home.path().join("test.sqlite3"), Arc::new(Denied(code)));
            for selected in [false, true] {
                let result =
                    load_loupe_preview(&dashboard, "poster", "jpg", LoupeSize::Standard, selected);
                assert_eq!(result.err(), Some(format!("HTTP {code}")));
            }
        }
    }

    const LEGACY_PID: &str = "0123abcdg7Synthetic01";
    const LEGACY_URL: &str = "https://ss1.sinaimg.cn/bmiddle/0123abcdg7Synthetic01&690";
    const WIDTH_PID: &str = "0123abcdg7Synthetic01&690";
    const WIDTH_URL: &str = "https://ss12.sinaimg.cn/mw690/0123abcdg7Synthetic01&690";

    struct LegacyRoute {
        canonical_status: u16,
        legacy_status: u16,
        bytes: Vec<u8>,
        requests: Mutex<Vec<String>>,
    }

    impl LegacyRoute {
        fn new(canonical_status: u16, legacy_status: u16) -> Self {
            let mut bytes = Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                100,
                600,
                image::Rgb([11, 22, 33]),
            ))
            .write_to(&mut bytes, ImageFormat::Jpeg)
            .unwrap();
            Self {
                canonical_status,
                legacy_status,
                bytes: bytes.into_inner(),
                requests: Mutex::default(),
            }
        }
    }

    impl CdnFetcher for LegacyRoute {
        fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
            self.requests.lock().unwrap().push(url.to_owned());
            let code = if url == LEGACY_URL || url == WIDTH_URL {
                self.legacy_status
            } else {
                assert!(url.starts_with("https://wx1.sinaimg.cn/"), "{url}");
                self.canonical_status
            };
            if code == 200 {
                Ok(self.bytes.clone())
            } else {
                Err(CdnError::Http(code))
            }
        }
    }

    #[test]
    fn stored_width_suffix_uses_one_extensionless_preview_and_keeps_gallery_crop_local() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("test.sqlite3");
        let cdn = Arc::new(LegacyRoute::new(404, 200));
        let dashboard = DashboardState::new(db.clone(), cdn.clone());
        let tile = load_gallery_thumbnail(&dashboard, WIDTH_PID, Some(".jpg"), 690).unwrap();
        assert_eq!(tile.size(0).height.0, 333);
        for (size, selected) in [(LoupeSize::Standard, true), (LoupeSize::Long, false)] {
            let preview = load_loupe_preview(&dashboard, WIDTH_PID, "JPEG", size, selected)
                .unwrap()
                .unwrap();
            assert_eq!(preview.size(0).height.0, 600);
        }
        assert_eq!(*cdn.requests.lock().unwrap(), [WIDTH_URL; 3]);
        assert!(!db.exists());
    }

    #[test]
    fn stored_width_suffix_never_retries_or_accepts_arbitrary_path_segments() {
        let home = tempfile::tempdir().unwrap();
        for status in [403, 404, 429, 503] {
            let cdn = Arc::new(LegacyRoute::new(200, status));
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            for (pid, ext) in [
                (WIDTH_PID, "png"),
                ("0123abcdg7Synthetic01&691", "jpg"),
                ("0123abcdg7Synthetic01&690&690", "jpg"),
                ("../unsafe&690", "jpg"),
                ("0123abcdgwSynthetic01&690", "jpg"),
            ] {
                assert!(load_gallery_thumbnail(&dashboard, pid, Some(ext), 690).is_err());
            }
            assert!(cdn.requests.lock().unwrap().is_empty());
            assert_eq!(
                load_gallery_thumbnail(&dashboard, WIDTH_PID, Some("jpg"), 690).err(),
                Some(format!("HTTP {status}"))
            );
            assert_eq!(*cdn.requests.lock().unwrap(), [WIDTH_URL]);
        }
    }

    #[test]
    fn missing_legacy_jpeg_uses_one_proportional_preview_without_database_writes() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("test.sqlite3");
        for code in [404, 410] {
            for (rendition, expected) in [
                (Rendition::Gallery(690), (100, 333)),
                (
                    Rendition::Loupe {
                        size: LoupeSize::Standard,
                        selected: true,
                    },
                    (100, 600),
                ),
                (
                    Rendition::Loupe {
                        size: LoupeSize::Long,
                        selected: false,
                    },
                    (100, 600),
                ),
                (Rendition::Standard(ThumbSize::Small), (50, 300)),
            ] {
                let cdn = Arc::new(LegacyRoute::new(code, 200));
                let dashboard = DashboardState::new(db.clone(), cdn.clone());
                let image =
                    fetch_thumbnail(&dashboard, LEGACY_PID, Some(".jpg"), rendition).unwrap();
                let size = image.size(0);
                assert_eq!((size.width.0, size.height.0), expected);
                assert_eq!(
                    *cdn.requests.lock().unwrap(),
                    [
                        format!(
                            "https://wx1.sinaimg.cn/{}/{LEGACY_PID}.jpg",
                            rendition.source().dir()
                        ),
                        LEGACY_URL.to_owned(),
                    ]
                );
                assert!(!db.exists());
            }
        }
    }

    #[test]
    fn legacy_route_is_never_probed_for_denial_throttle_or_nonlegacy_records() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("test.sqlite3");
        let canonical = format!("https://wx1.sinaimg.cn/mw690/{LEGACY_PID}.jpg");
        // A successful canonical preview remains preferred, and a denied or
        // unavailable service must not be queried through a different host.
        for code in [200, 401, 403, 418, 429, 503] {
            let cdn = Arc::new(LegacyRoute::new(code, 200));
            let dashboard = DashboardState::new(db.clone(), cdn.clone());
            let result = load_gallery_thumbnail(&dashboard, LEGACY_PID, Some("jpg"), 690);
            assert_eq!(result.is_ok(), code == 200);
            assert_eq!(
                cdn.requests.lock().unwrap().as_slice(),
                std::slice::from_ref(&canonical)
            );
        }
        for (pid, ext) in [
            ("0123abcdgwSynthetic01", "jpg"),
            ("001SyntheticPidExamplj31sb2d9q00", "jpg"),
            (LEGACY_PID, "png"),
            (LEGACY_PID, "gif"),
        ] {
            let cdn = Arc::new(LegacyRoute::new(404, 200));
            let dashboard = DashboardState::new(db.clone(), cdn.clone());
            assert!(load_gallery_thumbnail(&dashboard, pid, Some(ext), 690).is_err());
            assert_eq!(
                *cdn.requests.lock().unwrap(),
                ["mw690", "orj360"].map(|dir| format!("https://wx1.sinaimg.cn/{dir}/{pid}.{ext}"))
            );
        }
        let cdn = Arc::new(LegacyRoute::new(404, 200));
        let dashboard = DashboardState::new(db, cdn.clone());
        assert!(load_gallery_thumbnail(&dashboard, "../unsafe", Some("jpg"), 690).is_err());
        assert!(cdn.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn legacy_route_failure_is_final_without_probing_other_sizes() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("test.sqlite3");
        let canonical = format!("https://wx1.sinaimg.cn/mw690/{LEGACY_PID}.jpg");
        for code in [401, 403, 404, 410, 418, 429, 503] {
            let cdn = Arc::new(LegacyRoute::new(404, code));
            let dashboard = DashboardState::new(db.clone(), cdn.clone());
            assert_eq!(
                load_gallery_thumbnail(&dashboard, LEGACY_PID, Some("jpg"), 690).err(),
                Some(format!("HTTP {code}"))
            );
            assert_eq!(
                *cdn.requests.lock().unwrap(),
                [canonical.clone(), LEGACY_URL.to_owned()]
            );
        }
    }
}
