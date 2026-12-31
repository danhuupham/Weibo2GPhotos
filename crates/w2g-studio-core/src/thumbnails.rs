//! Bounded Sina thumbnail loading shared by Photos and the Albums Cover Sheet.

use std::io::Cursor;
use std::sync::Arc;

use gpui::RenderImage;
use image::{DynamicImage, Frame, ImageDecoder, ImageReader, Limits, imageops::FilterType};
use w2g_core::net::sina_cdn::{CdnClient, CdnError, ThumbSize};
use w2g_core::sina_cdn::legacy_sina_preview_url;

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
    fetch_thumbnail(dashboard, pid, ext, Rendition::Standard(size))
}

// 128 retained gallery thumbnails at this limit occupy at most 128 MiB of BGRA pixels.
const GALLERY_MAX_PIXELS: u32 = 512 * 512;

pub fn load_gallery_thumbnail(
    dashboard: &DashboardState,
    pid: &str,
    ext: Option<&str>,
) -> Result<Arc<RenderImage>, String> {
    // No original downloads: the smaller rendition may still be usable when the preview
    // is missing, undecodable, or over the existing 2 MiB response limit.
    fetch_thumbnail(dashboard, pid, ext, Rendition::Gallery)
}

#[derive(Clone, Copy)]
enum Rendition {
    Gallery,
    Standard(ThumbSize),
}

impl Rendition {
    fn source(self) -> ThumbSize {
        match self {
            Self::Gallery => ThumbSize::Preview,
            Self::Standard(size) => size,
        }
    }

    fn resize(self, image: DynamicImage) -> DynamicImage {
        if let Self::Standard(size) = self {
            let edge = match size {
                ThumbSize::Small => 300,
                ThumbSize::Grid => 360,
                ThumbSize::Medium => 690,
                ThumbSize::Preview => 1280,
            };
            return if image.width() > edge || image.height() > edge {
                image.resize(edge, edge, FilterType::Triangle)
            } else {
                image
            };
        }
        let (w, h) = (f64::from(image.width()), f64::from(image.height()));
        let scale = (1024. / w.max(h)).min((f64::from(GALLERY_MAX_PIXELS) / (w * h)).sqrt());
        if scale < 1. {
            // Round down: a long portrait can retain more detail than a square with the
            // same memory budget, without upscaling or distorting it to fill the tile.
            image.resize_exact(
                ((w * scale) as u32).max(1),
                ((h * scale) as u32).max(1),
                FilterType::CatmullRom,
            )
        } else {
            image
        }
    }
}

fn fetch_thumbnail(
    dashboard: &DashboardState,
    pid: &str,
    ext: Option<&str>,
    rendition: Rendition,
) -> Result<Arc<RenderImage>, String> {
    let alternatives: &[ThumbSize] = match rendition {
        Rendition::Gallery => &[ThumbSize::Medium, ThumbSize::Grid],
        // Unlike orj360, mw690 preserves the full frame in the Loupe.
        Rendition::Standard(ThumbSize::Preview) => &[ThumbSize::Medium],
        Rendition::Standard(_) => &[],
    };
    let mut alternatives = alternatives.iter();
    let mut source = rendition.source();
    loop {
        let (url, resolved_ext) = dashboard
            .resolve_thumb_url_with_ext_blocking(pid, ext, source)?
            .ok_or_else(|| "unknown pid".to_owned())?;
        let fetched = dashboard.cdn.fetch_bytes(&url);
        if source == rendition.source()
            && matches!(&fetched, Err(CdnError::Http(404 | 410)))
            && let Some(legacy) = legacy_sina_preview_url(pid, &resolved_ext)
        {
            // Only the first canonical rendition can select this one historical
            // route. Its result is final; never probe further sizes or shards.
            let bytes = dashboard
                .cdn
                .fetch_bytes(&legacy)
                .map_err(|err| err.to_string())?;
            return decode_thumbnail(&bytes, rendition, true);
        }
        let error = match fetched {
            Ok(bytes) => match decode_thumbnail(&bytes, rendition, source != ThumbSize::Small) {
                Ok(image) => return Ok(image),
                Err(error) => error,
            },
            Err(error) if error.permits_smaller_rendition() => error.to_string(),
            Err(error) => return Err(error.to_string()),
        };
        let Some(&next) = alternatives.next() else {
            return Err(error);
        };
        source = next;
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

    struct MockRenditions {
        large: Option<Vec<u8>>,
        medium: Option<Vec<u8>>,
        small: Vec<u8>,
        requests: Mutex<Vec<String>>,
    }

    impl CdnFetcher for MockRenditions {
        fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
            let dir = url.split('/').nth(3).unwrap();
            self.requests.lock().unwrap().push(dir.to_owned());
            match dir {
                "mw1024" => self
                    .large
                    .clone()
                    .ok_or_else(|| CdnError::Oversized("fixture".into())),
                "mw690" => self
                    .medium
                    .clone()
                    .ok_or_else(|| CdnError::Oversized("fixture".into())),
                "orj360" => Ok(self.small.clone()),
                other => panic!("unexpected rendition: {other}"),
            }
        }
    }

    #[test]
    fn gallery_uses_more_source_pixels_but_never_originals_or_oversized_static_frames() {
        let home = tempfile::tempdir().unwrap();
        for (source, expected) in [
            ((160, 2560), (64, 1024)),
            ((2560, 160), (1024, 64)),
            ((900, 900), (512, 512)),
            ((600, 900), (418, 627)),
            ((40, 20), (40, 20)),
        ] {
            let cdn = Arc::new(MockRenditions {
                large: Some(png(source.0, source.1)),
                medium: None,
                small: Vec::new(),
                requests: Mutex::default(),
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let render = load_gallery_thumbnail(&dashboard, "poster", Some("png")).unwrap();
            let size = render.size(0);
            assert_eq!((size.width.0, size.height.0), expected);
            assert_eq!(
                render.as_bytes(0).unwrap().len(),
                (expected.0 * expected.1 * 4) as usize
            );
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw1024"]);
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
        let render = decode_thumbnail(&bytes, Rendition::Gallery, true).unwrap();
        assert_eq!(render.frame_count(), 1);
        assert_eq!(&render.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn gallery_retries_small_rendition_for_unavailable_or_broken_previews() {
        let home = tempfile::tempdir().unwrap();
        for large in [None, Some(b"\xff\xd8\xff\xe0\0\x10JFIF".to_vec())] {
            let cdn = Arc::new(MockRenditions {
                large,
                medium: None,
                small: png(20, 30),
                requests: Mutex::default(),
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let render = load_gallery_thumbnail(&dashboard, "poster", Some("png")).unwrap();
            assert_eq!(render.as_bytes(0).unwrap().len(), 20 * 30 * 4);
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw1024", "mw690", "orj360"]);
        }
    }
    #[test]
    fn oversize_long_static_preview_uses_a_full_frame_medium_rendition() {
        let home = tempfile::tempdir().unwrap();
        for is_loupe in [true, false] {
            let cdn = Arc::new(MockRenditions {
                large: None,
                medium: Some(png(100, 600)),
                small: png(30, 70),
                requests: Mutex::default(),
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let image = if is_loupe {
                load_thumbnail(&dashboard, "poster", Some("png"), ThumbSize::Preview)
            } else {
                load_gallery_thumbnail(&dashboard, "poster", Some("png"))
            }
            .unwrap();
            let size = image.size(0);
            assert_eq!((size.width.0, size.height.0), (100, 600));
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw1024", "mw690"]);
        }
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
                    load_thumbnail(&dashboard, "poster", Some("jpg"), ThumbSize::Preview)
                } else {
                    load_gallery_thumbnail(&dashboard, "poster", Some("jpg"))
                };
                assert_eq!(result.err(), Some(format!("HTTP {code}")));
                let expected: &[&str] = match (code, loupe) {
                    (404 | 410, true) => &["mw1024", "mw690"],
                    (404 | 410, false) => &["mw1024", "mw690", "orj360"],
                    _ => &["mw1024"],
                };
                assert_eq!(*cdn.1.lock().unwrap(), expected);
            }
        }
    }

    const LEGACY_PID: &str = "0123abcdg7Synthetic01";
    const LEGACY_URL: &str = "https://ss1.sinaimg.cn/bmiddle/0123abcdg7Synthetic01&690";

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
            let code = if url == LEGACY_URL {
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
    fn missing_legacy_jpeg_uses_one_proportional_preview_without_database_writes() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("test.sqlite3");
        for code in [404, 410] {
            for (rendition, expected) in [
                (Rendition::Gallery, (100, 600)),
                (Rendition::Standard(ThumbSize::Preview), (100, 600)),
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
        let canonical = format!("https://wx1.sinaimg.cn/mw1024/{LEGACY_PID}.jpg");
        // A successful canonical preview remains preferred, and a denied or
        // unavailable service must not be queried through a different host.
        for code in [200, 401, 403, 418, 429, 503] {
            let cdn = Arc::new(LegacyRoute::new(code, 200));
            let dashboard = DashboardState::new(db.clone(), cdn.clone());
            let result = load_gallery_thumbnail(&dashboard, LEGACY_PID, Some("jpg"));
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
            assert!(load_gallery_thumbnail(&dashboard, pid, Some(ext)).is_err());
            assert_eq!(
                *cdn.requests.lock().unwrap(),
                ["mw1024", "mw690", "orj360"]
                    .map(|dir| format!("https://wx1.sinaimg.cn/{dir}/{pid}.{ext}"))
            );
        }
        let cdn = Arc::new(LegacyRoute::new(404, 200));
        let dashboard = DashboardState::new(db, cdn.clone());
        assert!(load_gallery_thumbnail(&dashboard, "../unsafe", Some("jpg")).is_err());
        assert!(cdn.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn legacy_route_failure_is_final_without_probing_other_sizes() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("test.sqlite3");
        let canonical = format!("https://wx1.sinaimg.cn/mw1024/{LEGACY_PID}.jpg");
        for code in [401, 403, 404, 410, 418, 429, 503] {
            let cdn = Arc::new(LegacyRoute::new(404, code));
            let dashboard = DashboardState::new(db.clone(), cdn.clone());
            assert_eq!(
                load_gallery_thumbnail(&dashboard, LEGACY_PID, Some("jpg")).err(),
                Some(format!("HTTP {code}"))
            );
            assert_eq!(
                *cdn.requests.lock().unwrap(),
                [canonical.clone(), LEGACY_URL.to_owned()]
            );
        }
    }
}
