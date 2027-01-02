//! Bounded Sina thumbnail loading shared by Photos and the Albums Cover Sheet.

use std::io::Cursor;
use std::sync::Arc;

use gpui::RenderImage;
use image::{
    DynamicImage, Frame, GenericImageView, ImageDecoder, ImageReader, Limits, imageops::FilterType,
};
use w2g_core::net::sina_cdn::{CdnClient, CdnError, ThumbSize};
use w2g_core::sina_cdn::{
    legacy_sina_preview_url, parse_sina_pid_dimensions, stored_width_preview_url,
};

use w2g_desktop::dashboard_cache::{CdnFetcher, DashboardState};

pub(crate) mod loupe_raster;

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
    NativeMedium,
    NativePreview,
}

impl LoupeSize {
    #[must_use]
    pub fn from_dimensions(width: Option<i64>, height: Option<i64>) -> Self {
        match (width, height) {
            (Some(w), Some(h)) if w > 0 && h > w.saturating_mul(2) => Self::Long,
            _ => Self::Standard,
        }
    }

    /// Choose a smaller proportional CDN rendition only when the recorded
    /// dimensions agree with the JPEG source ID in the same orientation.
    /// Otherwise retain the established full-preview ladder.
    #[must_use]
    pub fn from_record(pid: &str, width: Option<i64>, height: Option<i64>) -> Self {
        if let Some((w, h)) = parse_sina_pid_dimensions(pid) {
            let recorded = (width, height);
            if recorded == (Some(i64::from(w)), Some(i64::from(h)))
                && h <= LOUPE_MAX_EDGE
                && u64::from(w) * u64::from(h) <= u64::from(LOUPE_MAX_PIXELS)
            {
                return match w {
                    ..=690 => Self::NativeMedium,
                    691..=1024 => Self::NativePreview,
                    _ => Self::from_dimensions(width, height),
                };
            }
        }
        Self::from_dimensions(width, height)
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
const LOUPE_MAX_EDGE: u32 = 16_384;

/// Produce a display-sized raster from a cached still without changing or
/// enlarging the source. A no-op, animated image, or over-budget resize that
/// cannot be antialiased safely returns the same Arc. Callers should keep the
/// source and reuse the result while the physical target bounds are unchanged.
#[must_use]
pub fn resize_loupe_still(image: &Arc<RenderImage>, bounds: (u32, u32)) -> Arc<RenderImage> {
    if image.frame_count() != 1 {
        return Arc::clone(image);
    }
    let size = image.size(0);
    let (Ok(width), Ok(height)) = (u32::try_from(size.width.0), u32::try_from(size.height.0))
    else {
        return Arc::clone(image);
    };
    let Some(bgra) = image.as_bytes(0).and_then(|bytes| {
        loupe_raster::resize_bgra(
            bytes,
            (width, height),
            bounds,
            u64::from(LOUPE_MAX_PIXELS) * 4,
        )
    }) else {
        return Arc::clone(image);
    };
    Arc::new(RenderImage::new([Frame::new(bgra)]))
}

pub fn load_gallery_thumbnail(
    dashboard: &DashboardState,
    pid: &str,
    ext: Option<&str>,
    pixel_width: u32,
) -> Result<Arc<RenderImage>, String> {
    fetch_thumbnail(dashboard, pid, ext, Rendition::Gallery(pixel_width))
        .map_err(|err| err.to_string())
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum PreviewDetail {
    Invalid,
    Usable,
    Expected,
}

fn preview_pixels(image: &RenderImage) -> i64 {
    let size = image.size(0);
    i64::from(size.width.0) * i64::from(size.height.0)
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
                LoupeSize::Long | LoupeSize::NativePreview => ThumbSize::Preview,
                LoupeSize::NativeMedium => ThumbSize::Medium,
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
            if width <= target {
                return image;
            }
            if image.color().has_alpha() && image.pixels().any(|(_, _, pixel)| pixel.0[3] < 255) {
                // Match DynamicImage::resize's proportional rounding. Keep
                // the established crop, target and opaque fast path unchanged.
                let height = (f64::from(image.height()) * f64::from(target) / f64::from(width))
                    .round()
                    .max(1.) as u32;
                return DynamicImage::ImageRgba8(loupe_raster::resize_translucent_gallery(
                    &image.into_rgba8(),
                    (target, height),
                ));
            }
            return image.resize(target, image.height(), FilterType::Lanczos3);
        }
        if matches!(self, Self::Loupe { .. }) {
            return fit_preview(image, f64::from(LOUPE_MAX_EDGE), LOUPE_MAX_PIXELS);
        }
        let edge = match self.source() {
            ThumbSize::Loupe => {
                return fit_preview(image, f64::from(LOUPE_MAX_EDGE), LOUPE_MAX_PIXELS);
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

    fn fallback(self, source: ThumbSize, error: &CdnError) -> Option<ThumbSize> {
        use ThumbSize::{Grid, Loupe, Medium, Preview};
        match self {
            Self::Loupe {
                size: LoupeSize::NativeMedium,
                ..
            } => {
                // Larger width prefixes cannot help an oversized native image.
                if matches!(error, CdnError::Oversized(_)) {
                    return None;
                }
                match source {
                    Medium => Some(Preview),
                    Preview => Some(Loupe),
                    _ => None,
                }
            }
            Self::Loupe {
                size: LoupeSize::NativePreview,
                ..
            } => match source {
                Preview if matches!(error, CdnError::Oversized(_)) => Some(Medium),
                Preview => Some(Loupe),
                Loupe => Some(Medium),
                _ => None,
            },
            _ => match source {
                Loupe => Some(Preview),
                Preview => Some(Medium),
                Medium if matches!(self, Self::Gallery(_)) => Some(Grid),
                _ => None,
            },
        }
    }

    fn native_preview_detail(
        self,
        source: ThumbSize,
        pid: &str,
        image: &RenderImage,
    ) -> PreviewDetail {
        let Self::Loupe {
            size: LoupeSize::NativeMedium | LoupeSize::NativePreview,
            ..
        } = self
        else {
            return PreviewDetail::Expected;
        };
        let Some((w, h)) = parse_sina_pid_dimensions(pid) else {
            return PreviewDetail::Invalid;
        };
        let size = image.size(0);
        let (actual_w, actual_h) = (i64::from(size.width.0), i64::from(size.height.0));
        if actual_w <= 0 || actual_h <= 0 {
            return PreviewDetail::Invalid;
        }
        // A small tier was chosen to fit the entire known native image. If
        // the CDN supplies a proportional but undersized image (including a
        // rendition rotated before applying its cap), try the larger route.
        // Once a larger route is reached, or the last smaller fallback is
        // needed, its own width cap defines the useful expected capacity.
        let native_required = source == self.source()
            || matches!(
                self,
                Self::Loupe {
                    size: LoupeSize::NativeMedium,
                    ..
                }
            ) && source == ThumbSize::Preview;
        let matches_expected = |w: u32, h: u32| {
            let route_cap = match source {
                ThumbSize::Medium => 690,
                ThumbSize::Preview => 1024,
                ThumbSize::Loupe => 2000,
                _ => w,
            };
            let fit_width_cap = |cap| {
                let width = w.min(cap);
                let height = ((u64::from(h) * u64::from(width) / u64::from(w)).max(1)) as u32;
                let (width, height) = fit_preview_dimensions(
                    width,
                    height,
                    f64::from(LOUPE_MAX_EDGE),
                    LOUPE_MAX_PIXELS,
                );
                (i64::from(width), i64::from(height))
            };
            let (expected_w, expected_h) =
                fit_width_cap(if native_required { w } else { route_cap });
            let (usable_w, usable_h) = fit_width_cap(route_cap);
            // Allow integer rounding (the CDN and our pixel budget can each
            // round once), but reject a crop or a tiny placeholder.
            if (actual_w * i64::from(h) - actual_h * i64::from(w)).abs() > 2 * i64::from(w.max(h))
                || (actual_w == 1 && actual_h == 1 && (w > 1 || h > 1))
            {
                return PreviewDetail::Invalid;
            }
            if actual_w + 1 >= expected_w && actual_h + 1 >= expected_h {
                PreviewDetail::Expected
            } else if 2 * actual_w >= usable_w && 2 * actual_h >= usable_h {
                // Assess that route's own width cap, even when its native
                // target is larger because the CDN rotated before resizing.
                // Keep the uncropped result while trying to recover detail.
                PreviewDetail::Usable
            } else {
                PreviewDetail::Invalid
            }
        };
        matches_expected(w, h).max(matches_expected(h, w))
    }
}

fn fit_preview_dimensions(width: u32, height: u32, max_edge: f64, max_pixels: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width), f64::from(height));
    let scale = (max_edge / w.max(h)).min((f64::from(max_pixels) / (w * h)).sqrt());
    if scale >= 1. {
        return (width, height);
    }
    // Round down so a long strip retains as much width as the cache permits.
    (((w * scale) as u32).max(1), ((h * scale) as u32).max(1))
}

fn fit_preview(image: DynamicImage, max_edge: f64, max_pixels: u32) -> DynamicImage {
    let (width, height) =
        fit_preview_dimensions(image.width(), image.height(), max_edge, max_pixels);
    if (width, height) == (image.width(), image.height()) {
        image
    } else {
        image.resize_exact(width, height, FilterType::Lanczos3)
    }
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
    // Retain at most the most detailed usable full-frame response while the
    // bounded native-width ladder tries to recover the remaining detail.
    let mut best_partial: Option<Arc<RenderImage>> = None;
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
                Ok(image) => {
                    let detail = rendition.native_preview_detail(source, pid, &image);
                    if detail == PreviewDetail::Expected {
                        return Ok(best_partial
                            .filter(|best| preview_pixels(best) > preview_pixels(&image))
                            .unwrap_or(image));
                    }
                    if detail == PreviewDetail::Usable
                        && best_partial
                            .as_ref()
                            .is_none_or(|best| preview_pixels(&image) > preview_pixels(best))
                    {
                        best_partial = Some(image);
                    }
                    CdnError::InvalidImage("preview is cropped or lacks expected image detail")
                }
                Err(error) => CdnError::Fetch(error),
            },
            Err(error @ CdnError::Oversized(_)) if prefetch => return Err(error),
            Err(error) if error.permits_smaller_rendition() => error,
            Err(error) => return Err(error),
        };
        let Some(next) = rendition.fallback(source, &error) else {
            return best_partial.ok_or(error);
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
    limits.max_image_height = Some(LOUPE_MAX_EDGE);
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
    let bgra = loupe_raster::rgba_to_bgra(rendition.resize(image).into_rgba8());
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

    #[test]
    fn loupe_still_display_raster_preserves_source_and_animation() {
        let pixels = RgbaImage::from_pixel(120, 80, Rgba([70, 50, 30, 255]));
        let source = Arc::new(RenderImage::new([Frame::new(pixels.clone())]));
        let resized = resize_loupe_still(&source, (90, 60));
        assert!(!Arc::ptr_eq(&source, &resized));
        assert_eq!(
            (resized.size(0).width.0, resized.size(0).height.0),
            (90, 60)
        );
        assert_eq!(resized.as_bytes(0).unwrap().len(), 90 * 60 * 4);
        assert_eq!(source.as_bytes(0).unwrap(), pixels.as_raw());
        assert!(Arc::ptr_eq(
            &source,
            &resize_loupe_still(&source, (160, 120))
        ));
        let animation = Arc::new(RenderImage::new(vec![
            Frame::new(pixels.clone()),
            Frame::new(pixels),
        ]));
        assert!(Arc::ptr_eq(
            &animation,
            &resize_loupe_still(&animation, (60, 40))
        ));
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
            for color in [[211, 73, 19, 255], [43, 187, 109, 255]] {
                gif.encode_frame(Frame::new(RgbaImage::from_pixel(3, 5, Rgba(color))))
                    .unwrap();
            }
        }
        let render = decode_thumbnail(&bytes, Rendition::Gallery(690), true).unwrap();
        assert_eq!(render.frame_count(), 1);
        assert_eq!(&render.as_bytes(0).unwrap()[..4], &[19, 73, 211, 255]);
        let animated = crate::gif_preview::decode_selected_gif(
            &bytes,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(render.as_bytes(0), animated.as_bytes(0));
        assert_eq!(&animated.as_bytes(1).unwrap()[..4], &[109, 187, 43, 255]);
    }

    #[test]
    fn translucent_gif_poster_and_animation_match_when_scaled_to_the_same_size() {
        let mut bytes = Vec::new();
        let mut gif = image::codecs::gif::GifEncoder::new(&mut bytes);
        for color in [[219, 37, 81, 255], [19, 73, 233, 255]] {
            gif.encode_frame(Frame::new(RgbaImage::from_fn(800, 1024, |x, _| {
                Rgba(if x % 2 == 0 { color } else { [0, 0, 0, 0] })
            })))
            .unwrap();
        }
        drop(gif);
        let poster = decode_thumbnail(&bytes, Rendition::Gallery(600), true).unwrap();
        let animation = crate::gif_preview::decode_selected_gif(
            &bytes,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let size = poster.size(0);
        assert_eq!((size.width.0, size.height.0), (600, 768));
        assert_eq!(poster.as_bytes(0), animation.as_bytes(0));
        let pixel = &poster.as_bytes(0).unwrap()[(300 + 600) * 4..(301 + 600) * 4];
        assert!((0 < pixel[3]) && (pixel[3] < 255), "{pixel:?}");
        assert!(
            pixel[..3]
                .iter()
                .zip([81_u8, 37, 219])
                .all(|(&a, b)| a.abs_diff(b) <= 1),
            "{pixel:?}"
        );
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
    fn agrees_with_encoded_native_width_before_requesting_a_smaller_source() {
        const NARROW: &str = "001SyntheticPidExamplj30go2s0q00";
        const WIDER: &str = "001SyntheticPidExamplj30p0460q00";
        assert_eq!(parse_sina_pid_dimensions(NARROW), Some((600, 3600)));
        assert_eq!(parse_sina_pid_dimensions(WIDER), Some((900, 5400)));
        for (pid, dims, size, expected) in [
            (NARROW, (600, 3600), LoupeSize::NativeMedium, "mw690"),
            // The CDN may apply EXIF orientation before imposing its width
            // cap. A swapped record must use the established preview route.
            (NARROW, (3600, 600), LoupeSize::Standard, "mw2000"),
            (WIDER, (900, 5400), LoupeSize::NativePreview, "mw1024"),
            // Preserve the established route when the original exceeds the decoder limit.
            (
                "001SyntheticPidExamplj30gofjkq00",
                (600, 20144),
                LoupeSize::Long,
                "mw1024",
            ),
            // Ambiguous or preview-derived local dimensions must not downgrade quality.
            (WIDER, (300, 1800), LoupeSize::Long, "mw1024"),
            ("opaque", (600, 360), LoupeSize::Standard, "mw2000"),
        ] {
            assert_eq!(
                LoupeSize::from_record(pid, Some(dims.0), Some(dims.1)),
                size
            );
            assert_eq!(
                Rendition::Loupe {
                    size,
                    selected: true
                }
                .source()
                .dir(),
                expected
            );
        }
        let home = tempfile::tempdir().unwrap();
        for selected in [false, true] {
            let cdn = Arc::new(MockRenditions {
                medium: Some(png(600, 3600)),
                ..Default::default()
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let preview =
                load_loupe_preview(&dashboard, NARROW, "jpg", LoupeSize::NativeMedium, selected)
                    .unwrap()
                    .unwrap();
            assert_eq!(
                (preview.size(0).width.0, preview.size(0).height.0),
                (600, 3600)
            );
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw690"]);
        }
    }

    #[test]
    fn native_loupe_rejects_crop_and_falls_back_without_requesting_the_original() {
        let home = tempfile::tempdir().unwrap();
        let pid = "001SyntheticPidExamplj30go2s0q00";
        let cdn = Arc::new(MockRenditions {
            // A square response would remove most of the long image.
            medium: Some(png(600, 600)),
            preview: Some(png(3600, 600)),
            ..Default::default()
        });
        let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
        let preview = load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, true)
            .unwrap()
            .unwrap();
        assert_eq!(
            (preview.size(0).width.0, preview.size(0).height.0),
            (3600, 600)
        );
        assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "mw1024"]);

        // An oversized native response cannot gain detail from a larger width prefix.
        let cdn = Arc::new(MockRenditions::default());
        let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
        assert!(load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, true).is_err());
        assert_eq!(*cdn.requests.lock().unwrap(), ["mw690"]);
    }

    #[test]
    fn adaptive_native_loupe_recovers_more_detail_from_proportional_responses() {
        let home = tempfile::tempdir().unwrap();
        let pid = "001SyntheticPidExamplj30go2s0q00";
        for (w, h) in [(1, 1), (60, 360)] {
            let cdn = Arc::new(MockRenditions {
                medium: Some(png(w, h)),
                preview: Some(png(600, 3600)),
                ..Default::default()
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            let preview = load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, true)
                .unwrap()
                .unwrap();
            assert_eq!(
                (preview.size(0).width.0, preview.size(0).height.0),
                (600, 3600)
            );
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "mw1024"]);
        }

        // The record may not yet reflect the JPEG's orientation. If the
        // CDN rotates before resizing, the small prefixes lose native detail.
        let cdn = Arc::new(MockRenditions {
            medium: Some(png(690, 115)),
            preview: Some(png(1024, 171)),
            large: Some(png(2000, 333)),
            ..Default::default()
        });
        let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
        let preview = load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, true)
            .unwrap()
            .unwrap();
        assert_eq!(
            (preview.size(0).width.0, preview.size(0).height.0),
            (2000, 333)
        );
        assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "mw1024", "mw2000"]);

        // An oversized 1024 response may try the proportional 690 fallback,
        // never a larger request. Its capacity is measured at that smaller cap.
        let cdn = Arc::new(MockRenditions {
            medium: Some(png(690, 4140)),
            ..Default::default()
        });
        let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
        let preview = load_loupe_preview(
            &dashboard,
            "001SyntheticPidExamplj30p0460q00",
            "jpg",
            LoupeSize::NativePreview,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (preview.size(0).width.0, preview.size(0).height.0),
            (690, 4140)
        );
        assert_eq!(*cdn.requests.lock().unwrap(), ["mw1024", "mw690"]);
    }

    #[test]
    fn adaptive_native_loupe_retains_the_best_usable_full_frame() {
        struct Ladder {
            medium: Vec<u8>,
            preview: Result<Vec<u8>, u16>,
            large: u16,
            requests: Mutex<Vec<String>>,
        }
        impl CdnFetcher for Ladder {
            fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
                let dir = url.split('/').nth(3).unwrap();
                self.requests.lock().unwrap().push(dir.to_owned());
                match dir {
                    "mw690" => Ok(self.medium.clone()),
                    "mw1024" => self.preview.clone().map_err(CdnError::Http),
                    "mw2000" => Err(CdnError::Http(self.large)),
                    _ => panic!("unexpected rendition: {dir}"),
                }
            }
        }
        let home = tempfile::tempdir().unwrap();
        let pid = "001SyntheticPidExamplj30go2s0q00";
        for selected in [false, true] {
            for (medium, preview, expected) in [
                ((500, 3000), Err(404), Some((500, 3000))),
                ((690, 115), Err(404), Some((690, 115))),
                ((60, 10), Err(404), None),
                ((450, 2700), Ok(png(500, 3000)), Some((500, 3000))),
                ((500, 3000), Ok(png(450, 2700)), Some((500, 3000))),
                ((1, 1), Err(404), None),
                ((60, 360), Err(404), None),
                ((500, 500), Err(404), None),
            ] {
                let cdn = Arc::new(Ladder {
                    medium: png(medium.0, medium.1),
                    preview,
                    large: 404,
                    requests: Mutex::default(),
                });
                let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
                let result =
                    load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, selected);
                if let Some(expected) = expected {
                    let image = result.unwrap().unwrap();
                    assert_eq!((image.size(0).width.0, image.size(0).height.0), expected);
                } else {
                    assert!(
                        result.is_err(),
                        "a tiny or cropped image is not a full-frame fallback"
                    );
                }
                assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "mw1024", "mw2000"]);
            }
        }
        // NativePreview can also fall back to a nominally complete 690
        // rendition. Do not replace a better proportional response with it.
        let cdn = Arc::new(Ladder {
            medium: png(690, 4140),
            preview: Ok(png(800, 4800)),
            large: 404,
            requests: Mutex::default(),
        });
        let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
        let image = load_loupe_preview(
            &dashboard,
            "001SyntheticPidExamplj30p0460q00",
            "jpg",
            LoupeSize::NativePreview,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (800, 4800));
        assert_eq!(*cdn.requests.lock().unwrap(), ["mw1024", "mw2000", "mw690"]);

        // A later access denial or throttling is terminal, even if a prior
        // response had some useful detail.
        for code in [401, 403, 418, 429, 503] {
            let cdn = Arc::new(Ladder {
                medium: png(500, 3000),
                preview: Err(code),
                large: 404,
                requests: Mutex::default(),
            });
            let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
            assert_eq!(
                load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, true).err(),
                Some(format!("HTTP {code}"))
            );
            assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "mw1024"]);
        }
    }

    #[test]
    fn adaptive_native_loupe_does_not_cache_an_inferior_prefetch_when_larger_exceeds_budget() {
        let home = tempfile::tempdir().unwrap();
        let cdn = Arc::new(MockRenditions {
            medium: Some(png(500, 3000)),
            ..Default::default()
        });
        let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
        let pid = "001SyntheticPidExamplj30go2s0q00";
        // Prefetch must defer an over-budget upgrade so selection can retry.
        assert!(
            load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, false)
                .unwrap()
                .is_none()
        );
        assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "mw1024"]);
        cdn.requests.lock().unwrap().clear();
        let image = load_loupe_preview(&dashboard, pid, "jpg", LoupeSize::NativeMedium, true)
            .unwrap()
            .unwrap();
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (500, 3000));
        assert_eq!(*cdn.requests.lock().unwrap(), ["mw690", "mw1024"]);
    }

    #[test]
    fn adaptive_native_sources_do_not_turn_denials_into_larger_requests() {
        struct Denial(u16, Mutex<Vec<String>>);
        impl CdnFetcher for Denial {
            fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
                self.1
                    .lock()
                    .unwrap()
                    .push(url.split('/').nth(3).unwrap().to_owned());
                Err(CdnError::Http(self.0))
            }
        }
        let home = tempfile::tempdir().unwrap();
        for (size, expected) in [
            (LoupeSize::NativeMedium, "mw690"),
            (LoupeSize::NativePreview, "mw1024"),
        ] {
            for code in [401, 403, 418, 429, 503] {
                let cdn = Arc::new(Denial(code, Mutex::default()));
                let dashboard = DashboardState::new(home.path().join("test.sqlite3"), cdn.clone());
                let result = load_loupe_preview(
                    &dashboard,
                    "001SyntheticPidExamplj30go2s0q00",
                    "jpg",
                    size,
                    true,
                );
                assert_eq!(result.err(), Some(format!("HTTP {code}")));
                assert_eq!(*cdn.1.lock().unwrap(), [expected]);
            }
        }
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
