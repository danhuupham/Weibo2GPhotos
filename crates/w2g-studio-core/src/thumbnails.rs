//! Bounded Sina thumbnail loading shared by Photos and the Albums Cover Sheet.

use std::io::Cursor;
use std::sync::Arc;

use gpui::RenderImage;
use image::{DynamicImage, Frame, ImageDecoder, ImageReader, Limits, imageops::FilterType};
use w2g_core::net::sina_cdn::{CdnClient, CdnError, ThumbSize};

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
    let (url, _) = dashboard
        .resolve_thumb_url_with_ext_blocking(pid, ext, size)?
        .ok_or_else(|| "unknown pid".to_owned())?;
    let bytes = dashboard
        .cdn
        .fetch_bytes(&url)
        .map_err(|err| err.to_string())?;
    decode_thumbnail(&bytes, size)
}

fn decode_thumbnail(bytes: &[u8], size: ThumbSize) -> Result<Arc<RenderImage>, String> {
    let max_edge = match size {
        ThumbSize::Small => 300,
        ThumbSize::Grid => 360,
        ThumbSize::Preview => 1280,
    };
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
    let orientation = if matches!(size, ThumbSize::Grid | ThumbSize::Preview) {
        decoder.orientation().ok()
    } else {
        None
    };
    let mut image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    if image.width() > max_edge || image.height() > max_edge {
        image = image.resize(max_edge, max_edge, FilterType::Triangle);
    }
    let mut bgra = image.into_rgba8();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([Frame::new(bgra)])))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use w2g_core::net::sina_cdn::ThumbSize;

    use super::decode_thumbnail;

    #[test]
    fn invalid_images_fail_and_valid_pixels_use_gpunative_order() {
        assert!(decode_thumbnail(b"not an image", ThumbSize::Small).is_err());
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(1, 1, Rgba([11, 22, 33, 255])));
        let mut png = Cursor::new(Vec::new());
        image
            .write_to(&mut png, ImageFormat::Png)
            .expect("encode the synthetic PNG");
        let render =
            decode_thumbnail(png.get_ref(), ThumbSize::Small).expect("decode the synthetic PNG");
        assert_eq!(render.as_bytes(0), Some([33, 22, 11, 255].as_slice()));
    }
}
